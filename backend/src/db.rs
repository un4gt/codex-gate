mod api_key_usage;
pub(crate) mod price_sync;
mod provider_config;
pub mod upstream_config;
pub use provider_config::ProviderBundle;

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{PgPool, Postgres, QueryBuilder, Row, Sqlite, SqlitePool};

use crate::api_key_usage::ApiKeyLimit;
use crate::crypto;
use crate::pricing::{PriceCard, PriceVersion};
#[cfg(test)]
use crate::request_overrides::RequestOverrides;
use crate::types::{
    ApiKeyAuth, GatewayModelPolicy, ModelAlias, ModelAliasTarget, ModelPrice, ModelRoute,
    PricingReconciliationKeyRow, ProviderGroup, ProviderGroupMembership, ProviderGroupRef,
    ProviderModel, RequestLogRow, RuntimeSettingRow, StatsDailyRow, StatsEventRow, StatsHourlyRow,
    StatsOverviewAggRow, StatsOverviewCubeRow, StatsProviderUsageTotalsRow,
    StatsUpstreamKeyUsageRow, StatsUsageBreakdownRow, UpstreamEndpoint, UpstreamKey,
    UpstreamKeyMeta, UpstreamKeyModel, UpstreamProvider,
};
#[cfg(test)]
use crate::types::{PricingUsageGroupRow, StatsApiKeyBreakdownRow, StatsSeriesCostGroupRow};

static STATS_DATA_GENERATION: AtomicU64 = AtomicU64::new(1);

pub fn stats_generation() -> u64 {
    STATS_DATA_GENERATION.load(Ordering::Acquire)
}

pub(crate) fn bump_stats_generation() {
    STATS_DATA_GENERATION.fetch_add(1, Ordering::Release);
}

const REQUEST_LOG_SELECT_COLUMNS: &str = r#"
  request_logs.id, request_logs.time_ms, request_logs.api_key_id, request_logs.provider_id, request_logs.endpoint_id, request_logs.upstream_key_id,
  request_logs.api_format, request_logs.upstream_api_format, request_logs.model, request_logs.http_status, request_logs.error_type, request_logs.error_message,
  request_logs.input_tokens, request_logs.output_tokens, request_logs.cache_read_input_tokens, request_logs.cache_creation_input_tokens,
  request_logs.reasoning_output_tokens, request_logs.usage_observed,
  request_logs.price_version_id, request_logs.price_tier_index,
  request_logs.t_stream_ms, request_logs.t_first_byte_ms, request_logs.t_first_token_ms, request_logs.duration_ms,
  request_logs.span_kind, request_logs.transport, request_logs.parent_id, request_logs.ws_session_id,
  request_logs.routing_trace_json, request_logs.ttft_source, request_logs.requested_reasoning_effort, request_logs.upstream_reasoning_effort, request_logs.requested_service_tier, request_logs.upstream_service_tier, request_logs.service_tier,
  request_logs.created_at_ms
"#;

#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct ProviderModelPatch {
    pub alias: Option<Option<String>>,
    pub enabled: Option<bool>,
    pub responses_via_chat_enabled: Option<bool>,
    pub messages_via_chat_enabled: Option<bool>,
    pub messages_via_responses_enabled: Option<bool>,
}

#[derive(Default)]
pub struct ApiKeySettings<'a> {
    pub name: &'a str,
    pub enabled: bool,
    pub expires_at_ms: Option<i64>,
    pub log_enabled: bool,
    pub usage_limit: Option<Option<ApiKeyLimit>>,
}

impl ApiKeySettings<'_> {
    fn encoded_usage_limit(&self) -> Result<Option<String>, DbError> {
        self.usage_limit
            .flatten()
            .map(|limit| {
                serde_json::to_string(&limit).map_err(|error| DbError::new(error.to_string()))
            })
            .transpose()
    }
}

#[derive(Debug)]
pub struct DbError {
    msg: String,
}

impl DbError {
    pub fn new(msg: impl Into<String>) -> Self {
        Self { msg: msg.into() }
    }
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for DbError {}

impl From<sqlx::Error> for DbError {
    fn from(value: sqlx::Error) -> Self {
        Self::new(value.to_string())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestLogStatusFilter {
    Anomaly,
    StreamAnomaly2xx,
}

#[derive(Clone, Debug, Default)]
pub struct RequestLogFilter {
    pub query: Option<String>,
    pub model: Option<String>,
    pub provider_id: Option<i64>,
    pub endpoint_id: Option<i64>,
    pub upstream_key_id: Option<i64>,
    pub api_key_id: Option<i64>,
    pub api_key_log_enabled: Option<bool>,
    pub api_format: Option<String>,
    pub error_type: Option<String>,
    pub status_class: Option<i32>,
    pub status_filter: Option<RequestLogStatusFilter>,
    pub time_from_ms: Option<i64>,
    pub time_to_ms: Option<i64>,
    pub duration_ms_min: Option<i64>,
    pub duration_ms_max: Option<i64>,
    pub total_tokens_min: Option<i64>,
    pub total_tokens_max: Option<i64>,
    pub usage_observed: Option<bool>,
    pub reasoning_output_tokens_min: Option<i64>,
    pub reasoning_output_tokens_max: Option<i64>,
    pub cache_read_input_tokens_min: Option<i64>,
    pub cache_read_input_tokens_max: Option<i64>,
    pub cache_creation_input_tokens_min: Option<i64>,
    pub cache_creation_input_tokens_max: Option<i64>,
}

fn beta_features_to_json(features: &[String]) -> String {
    serde_json::to_string(features).unwrap_or_else(|_| "[]".to_string())
}

fn beta_features_from_json(raw: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<Vec<String>>(raw) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in value {
        let item = item.trim();
        if item.is_empty() || out.iter().any(|existing| existing == item) {
            continue;
        }
        out.push(item.to_string());
    }
    out
}

#[derive(Clone)]
pub enum Database {
    Sqlite(SqlitePool),
    Postgres(PgPool),
}

impl Database {
    pub async fn connect(dsn: &str, max_connections: u32) -> Result<Self, DbError> {
        if dsn.starts_with("sqlite:") {
            let mut opts =
                SqliteConnectOptions::from_str(dsn).map_err(|e| DbError::new(e.to_string()))?;
            opts = opts
                .create_if_missing(true)
                .statement_cache_capacity(128)
                .busy_timeout(std::time::Duration::from_secs(5));

            let pool = SqlitePoolOptions::new()
                .max_connections(max_connections)
                .after_connect(|conn, _meta| {
                    Box::pin(async move {
                        // Connection-local SQLite pragmas: enable foreign keys, cap per-connection
                        // heap page cache to 512 KiB (OS page cache handles warm reads), and spill
                        // large temporary sort/group B-trees to disk instead of process RAM.
                        let _ = sqlx::query("PRAGMA foreign_keys = ON;")
                            .execute(&mut *conn)
                            .await;
                        let _ = sqlx::query("PRAGMA cache_size = -512;")
                            .execute(&mut *conn)
                            .await;
                        let _ = sqlx::query("PRAGMA temp_store = FILE;").execute(conn).await;
                        Ok(())
                    })
                })
                .connect_with(opts)
                .await?;

            // Sensible defaults for a single-node gateway.
            // WAL improves concurrent reads; NORMAL is a good tradeoff for durability vs throughput.
            let _ = sqlx::query("PRAGMA journal_mode = WAL;")
                .execute(&pool)
                .await;
            let _ = sqlx::query("PRAGMA synchronous = NORMAL;")
                .execute(&pool)
                .await;

            return Ok(Database::Sqlite(pool));
        }

        if dsn.starts_with("postgres:") || dsn.starts_with("postgresql:") {
            let opts = PgConnectOptions::from_str(dsn)
                .map_err(|e| DbError::new(e.to_string()))?
                .statement_cache_capacity(128);
            let pool = PgPoolOptions::new()
                .max_connections(max_connections)
                .connect_with(opts)
                .await?;
            return Ok(Database::Postgres(pool));
        }

        Err(DbError::new(format!("unsupported DB_DSN scheme: {dsn}")))
    }

    pub async fn ping(&self) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                sqlx::query("SELECT 1").execute(pool).await?;
            }
            Database::Postgres(pool) => {
                sqlx::query("SELECT 1").execute(pool).await?;
            }
        }
        Ok(())
    }

    pub async fn migrate(&self) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => migrate_sqlite(pool).await,
            Database::Postgres(pool) => migrate_postgres(pool).await,
        }?;
        self.migrate_price_sync().await?;
        self.migrate_upstream_config().await?;
        self.migrate_api_key_usage().await
    }

    pub async fn find_api_key_by_hash(
        &self,
        key_hash: &str,
    ) -> Result<Option<ApiKeyAuth>, DbError> {
        let mut item = match self {
            Database::Sqlite(pool) => {
                let row = sqlx::query(
                    r#"
SELECT id, enabled, expires_at_ms, log_enabled, name, created_at_ms, usage_limit
FROM api_keys
WHERE key_hash = ?
LIMIT 1
"#,
                )
                .bind(key_hash)
                .fetch_optional(pool)
                .await?;

                let Some(row) = row else {
                    return Ok(None);
                };

                Some(ApiKeyAuth {
                    id: row.get::<i64, _>("id"),
                    created_at_ms: row.get("created_at_ms"),
                    usage_limit: api_key_usage::decode_limit(row.get("usage_limit"))?,
                    policy_limits: crate::api_key_usage::ApiKeyPolicyLimits::default(),
                    enabled: row.get::<i64, _>("enabled") != 0,
                    expires_at_ms: row.get::<Option<i64>, _>("expires_at_ms"),
                    log_enabled: row.get::<i64, _>("log_enabled") != 0,
                    name: row.get::<String, _>("name"),
                    provider_groups: Vec::new(),
                    allowed_provider_ids: Vec::new(),
                })
            }
            Database::Postgres(pool) => {
                let row = sqlx::query(
                    r#"
SELECT id, enabled, expires_at_ms, log_enabled, name, created_at_ms, usage_limit
FROM api_keys
WHERE key_hash = $1
LIMIT 1
"#,
                )
                .bind(key_hash)
                .fetch_optional(pool)
                .await?;

                let Some(row) = row else {
                    return Ok(None);
                };

                Some(ApiKeyAuth {
                    id: row.get::<i64, _>("id"),
                    created_at_ms: row.get("created_at_ms"),
                    usage_limit: api_key_usage::decode_limit(row.get("usage_limit"))?,
                    policy_limits: crate::api_key_usage::ApiKeyPolicyLimits::default(),
                    enabled: row.get::<bool, _>("enabled"),
                    expires_at_ms: row.get::<Option<i64>, _>("expires_at_ms"),
                    log_enabled: row.get::<bool, _>("log_enabled"),
                    name: row.get::<String, _>("name"),
                    provider_groups: Vec::new(),
                    allowed_provider_ids: Vec::new(),
                })
            }
        };
        if let Some(value) = item.as_mut() {
            let (groups, allowed, policy) = tokio::try_join!(
                self.list_api_key_provider_groups(value.id),
                self.allowed_provider_ids(value.id),
                self.get_api_key_policy(value.id),
            )?;
            value.provider_groups = groups;
            value.allowed_provider_ids = allowed;
            value.policy_limits = policy;
        }
        Ok(item)
    }

    pub async fn insert_api_key(
        &self,
        key_hash: &str,
        settings: &ApiKeySettings<'_>,
        now_ms: i64,
    ) -> Result<i64, DbError> {
        let limit = settings.encoded_usage_limit()?;
        match self {
            Database::Sqlite(pool) => {
                let res = sqlx::query(
                    r#"
INSERT INTO api_keys (key_hash, name, enabled, expires_at_ms, log_enabled, created_at_ms, updated_at_ms, usage_limit)
VALUES (?, ?, ?, ?, ?, ?, ?, ?)
"#,
                )
                .bind(key_hash)
                .bind(settings.name)
                .bind(i64::from(settings.enabled))
                .bind(settings.expires_at_ms)
                .bind(i64::from(settings.log_enabled))
                .bind(now_ms)
                .bind(now_ms)
                .bind(limit)
                .execute(pool)
                .await?;
                bump_stats_generation();
                Ok(res.last_insert_rowid())
            }
            Database::Postgres(pool) => {
                let row = sqlx::query(
                    r#"
INSERT INTO api_keys (key_hash, name, enabled, expires_at_ms, log_enabled, created_at_ms, updated_at_ms, usage_limit)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
RETURNING id
"#,
                )
                .bind(key_hash)
                .bind(settings.name)
                .bind(settings.enabled)
                .bind(settings.expires_at_ms)
                .bind(settings.log_enabled)
                .bind(now_ms)
                .bind(now_ms)
                .bind(limit)
                .fetch_one(pool)
                .await?;
                bump_stats_generation();
                Ok(row.get::<i64, _>("id"))
            }
        }
    }

    pub async fn list_api_keys(&self) -> Result<Vec<ApiKeyAuth>, DbError> {
        let mut items: Vec<ApiKeyAuth> = match self {
            Database::Sqlite(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, enabled, expires_at_ms, log_enabled, name, created_at_ms, usage_limit
FROM api_keys
ORDER BY id DESC
"#,
                )
                .fetch_all(pool)
                .await?;
                rows.into_iter()
                    .map(|row| {
                        Ok(ApiKeyAuth {
                            id: row.get::<i64, _>("id"),
                            created_at_ms: row.get("created_at_ms"),
                            usage_limit: api_key_usage::decode_limit(row.get("usage_limit"))?,
                            policy_limits: crate::api_key_usage::ApiKeyPolicyLimits::default(),
                            enabled: row.get::<i64, _>("enabled") != 0,
                            expires_at_ms: row.get::<Option<i64>, _>("expires_at_ms"),
                            log_enabled: row.get::<i64, _>("log_enabled") != 0,
                            name: row.get::<String, _>("name"),
                            provider_groups: Vec::new(),
                            allowed_provider_ids: Vec::new(),
                        })
                    })
                    .collect::<Result<_, DbError>>()?
            }
            Database::Postgres(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, enabled, expires_at_ms, log_enabled, name, created_at_ms, usage_limit
FROM api_keys
ORDER BY id DESC
"#,
                )
                .fetch_all(pool)
                .await?;
                rows.into_iter()
                    .map(|row| {
                        Ok(ApiKeyAuth {
                            id: row.get::<i64, _>("id"),
                            created_at_ms: row.get("created_at_ms"),
                            usage_limit: api_key_usage::decode_limit(row.get("usage_limit"))?,
                            policy_limits: crate::api_key_usage::ApiKeyPolicyLimits::default(),
                            enabled: row.get::<bool, _>("enabled"),
                            expires_at_ms: row.get::<Option<i64>, _>("expires_at_ms"),
                            log_enabled: row.get::<bool, _>("log_enabled"),
                            name: row.get::<String, _>("name"),
                            provider_groups: Vec::new(),
                            allowed_provider_ids: Vec::new(),
                        })
                    })
                    .collect::<Result<_, DbError>>()?
            }
        };
        let (groups_by_key, allowed_by_key, policies_by_key) = tokio::try_join!(
            self.list_all_api_key_provider_groups(),
            self.list_all_allowed_provider_ids(),
            self.list_api_key_policies(),
        )?;
        for item in &mut items {
            item.provider_groups = groups_by_key.get(&item.id).cloned().unwrap_or_default();
            item.allowed_provider_ids = allowed_by_key.get(&item.id).cloned().unwrap_or_default();
            item.policy_limits = policies_by_key.get(&item.id).copied().unwrap_or_default();
        }
        Ok(items)
    }

    pub async fn find_api_key_by_id(&self, id: i64) -> Result<Option<ApiKeyAuth>, DbError> {
        let mut item = match self {
            Database::Sqlite(pool) => {
                let row = sqlx::query(
                    r#"
SELECT id, enabled, expires_at_ms, log_enabled, name, created_at_ms, usage_limit
FROM api_keys
WHERE id = ?
LIMIT 1
"#,
                )
                .bind(id)
                .fetch_optional(pool)
                .await?;
                let Some(row) = row else {
                    return Ok(None);
                };
                Some(ApiKeyAuth {
                    id: row.get::<i64, _>("id"),
                    created_at_ms: row.get("created_at_ms"),
                    usage_limit: api_key_usage::decode_limit(row.get("usage_limit"))?,
                    policy_limits: crate::api_key_usage::ApiKeyPolicyLimits::default(),
                    enabled: row.get::<i64, _>("enabled") != 0,
                    expires_at_ms: row.get::<Option<i64>, _>("expires_at_ms"),
                    log_enabled: row.get::<i64, _>("log_enabled") != 0,
                    name: row.get::<String, _>("name"),
                    provider_groups: Vec::new(),
                    allowed_provider_ids: Vec::new(),
                })
            }
            Database::Postgres(pool) => {
                let row = sqlx::query(
                    r#"
SELECT id, enabled, expires_at_ms, log_enabled, name, created_at_ms, usage_limit
FROM api_keys
WHERE id = $1
LIMIT 1
"#,
                )
                .bind(id)
                .fetch_optional(pool)
                .await?;
                let Some(row) = row else {
                    return Ok(None);
                };
                Some(ApiKeyAuth {
                    id: row.get::<i64, _>("id"),
                    created_at_ms: row.get("created_at_ms"),
                    usage_limit: api_key_usage::decode_limit(row.get("usage_limit"))?,
                    policy_limits: crate::api_key_usage::ApiKeyPolicyLimits::default(),
                    enabled: row.get::<bool, _>("enabled"),
                    expires_at_ms: row.get::<Option<i64>, _>("expires_at_ms"),
                    log_enabled: row.get::<bool, _>("log_enabled"),
                    name: row.get::<String, _>("name"),
                    provider_groups: Vec::new(),
                    allowed_provider_ids: Vec::new(),
                })
            }
        };
        if let Some(value) = item.as_mut() {
            let (groups, allowed, policy) = tokio::try_join!(
                self.list_api_key_provider_groups(value.id),
                self.allowed_provider_ids(value.id),
                self.get_api_key_policy(value.id),
            )?;
            value.provider_groups = groups;
            value.allowed_provider_ids = allowed;
            value.policy_limits = policy;
        }
        Ok(item)
    }

    pub async fn update_api_key(
        &self,
        id: i64,
        settings: &ApiKeySettings<'_>,
        now_ms: i64,
    ) -> Result<(), DbError> {
        let limit = settings.encoded_usage_limit()?;
        match self {
            Database::Sqlite(pool) => {
                sqlx::query(
                    r#"
UPDATE api_keys
SET name = ?, enabled = ?, expires_at_ms = ?, log_enabled = ?, updated_at_ms = ?,
    usage_limit = CASE WHEN ? THEN ? ELSE usage_limit END
WHERE id = ?
"#,
                )
                .bind(settings.name)
                .bind(i64::from(settings.enabled))
                .bind(settings.expires_at_ms)
                .bind(i64::from(settings.log_enabled))
                .bind(now_ms)
                .bind(settings.usage_limit.is_some())
                .bind(limit)
                .bind(id)
                .execute(pool)
                .await?;
            }
            Database::Postgres(pool) => {
                sqlx::query(
                    r#"
UPDATE api_keys
SET name = $1, enabled = $2, expires_at_ms = $3, log_enabled = $4, updated_at_ms = $5,
    usage_limit = CASE WHEN $6 THEN $7 ELSE usage_limit END
WHERE id = $8
"#,
                )
                .bind(settings.name)
                .bind(settings.enabled)
                .bind(settings.expires_at_ms)
                .bind(settings.log_enabled)
                .bind(now_ms)
                .bind(settings.usage_limit.is_some())
                .bind(limit)
                .bind(id)
                .execute(pool)
                .await?;
            }
        }
        bump_stats_generation();
        Ok(())
    }

    pub async fn delete_api_key(&self, id: i64) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                sqlx::query(
                    r#"
DELETE FROM api_keys
WHERE id = ?
"#,
                )
                .bind(id)
                .execute(pool)
                .await?;
            }
            Database::Postgres(pool) => {
                sqlx::query(
                    r#"
DELETE FROM api_keys
WHERE id = $1
"#,
                )
                .bind(id)
                .execute(pool)
                .await?;
            }
        }
        bump_stats_generation();
        Ok(())
    }

    #[cfg(test)]
    #[expect(
        clippy::too_many_arguments,
        reason = "insert path mirrors upstream_providers table columns for explicit SQL binding"
    )]
    pub async fn insert_upstream_provider(
        &self,
        name: &str,
        provider_type: &str,
        enabled: bool,
        priority: i32,
        weight: i32,
        supports_include_usage: bool,
        websocket_enabled: bool,
        beta_features: &[String],
        request_overrides: &RequestOverrides,
        key_selection_strategy: &str,
        max_attempts: i32,
        max_concurrency: Option<i32>,
        circuit_breaker_enabled: bool,
        circuit_breaker_failure_threshold: i32,
        circuit_breaker_open_ms: i64,
        circuit_breaker_half_open_success_threshold: i32,
        now_ms: i64,
    ) -> Result<i64, DbError> {
        match self {
            Database::Sqlite(pool) => {
                let res = sqlx::query(
                    r#"
INSERT INTO upstream_providers (
  name, provider_type, enabled, priority, weight, supports_include_usage, websocket_enabled,
  beta_features, request_overrides_json, key_selection_strategy, max_attempts, max_concurrency,
  circuit_breaker_enabled, circuit_breaker_failure_threshold, circuit_breaker_open_ms,
  circuit_breaker_half_open_success_threshold, created_at_ms, updated_at_ms
)
VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
"#,
                )
                .bind(name)
                .bind(provider_type)
                .bind(if enabled { 1_i64 } else { 0_i64 })
                .bind(priority as i64)
                .bind(weight as i64)
                .bind(if supports_include_usage { 1_i64 } else { 0_i64 })
                .bind(if websocket_enabled { 1_i64 } else { 0_i64 })
                .bind(beta_features_to_json(beta_features))
                .bind(request_overrides.to_storage())
                .bind(key_selection_strategy)
                .bind(max_attempts as i64)
                .bind(max_concurrency.map(i64::from))
                .bind(if circuit_breaker_enabled {
                    1_i64
                } else {
                    0_i64
                })
                .bind(circuit_breaker_failure_threshold as i64)
                .bind(circuit_breaker_open_ms)
                .bind(circuit_breaker_half_open_success_threshold as i64)
                .bind(now_ms)
                .bind(now_ms)
                .execute(pool)
                .await?;
                bump_stats_generation();
                Ok(res.last_insert_rowid())
            }
            Database::Postgres(pool) => {
                let row = sqlx::query(
                    r#"
INSERT INTO upstream_providers (
  name, provider_type, enabled, priority, weight, supports_include_usage, websocket_enabled,
  beta_features, request_overrides_json, key_selection_strategy, max_attempts, max_concurrency,
  circuit_breaker_enabled, circuit_breaker_failure_threshold, circuit_breaker_open_ms,
  circuit_breaker_half_open_success_threshold, created_at_ms, updated_at_ms
)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)
RETURNING id
"#,
                )
                .bind(name)
                .bind(provider_type)
                .bind(enabled)
                .bind(priority)
                .bind(weight)
                .bind(supports_include_usage)
                .bind(websocket_enabled)
                .bind(beta_features_to_json(beta_features))
                .bind(request_overrides.to_storage())
                .bind(key_selection_strategy)
                .bind(max_attempts)
                .bind(max_concurrency)
                .bind(circuit_breaker_enabled)
                .bind(circuit_breaker_failure_threshold)
                .bind(circuit_breaker_open_ms)
                .bind(circuit_breaker_half_open_success_threshold)
                .bind(now_ms)
                .bind(now_ms)
                .fetch_one(pool)
                .await?;
                bump_stats_generation();
                Ok(row.get::<i64, _>("id"))
            }
        }
    }

    pub async fn update_upstream_provider(
        &self,
        provider: &UpstreamProvider,
        now_ms: i64,
    ) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                sqlx::query(
                    r#"
UPDATE upstream_providers
SET name = ?, provider_type = ?, enabled = ?, priority = ?, weight = ?, supports_include_usage = ?, websocket_enabled = ?, beta_features = ?, request_overrides_json = ?, key_selection_strategy = ?, max_attempts = ?, max_concurrency = ?, circuit_breaker_enabled = ?, circuit_breaker_failure_threshold = ?, circuit_breaker_open_ms = ?, circuit_breaker_half_open_success_threshold = ?, updated_at_ms = ?
WHERE id = ?
"#,
                )
                .bind(&provider.name)
                .bind(&provider.provider_type)
                .bind(if provider.enabled { 1_i64 } else { 0_i64 })
                .bind(provider.priority as i64)
                .bind(provider.weight as i64)
                .bind(if provider.supports_include_usage { 1_i64 } else { 0_i64 })
                .bind(if provider.websocket_enabled { 1_i64 } else { 0_i64 })
                .bind(beta_features_to_json(&provider.beta_features))
                .bind(provider.request_overrides.to_storage())
                .bind(&provider.key_selection_strategy)
                .bind(provider.max_attempts as i64)
                .bind(provider.max_concurrency.map(i64::from))
                .bind(if provider.circuit_breaker_enabled {
                    1_i64
                } else {
                    0_i64
                })
                .bind(provider.circuit_breaker_failure_threshold as i64)
                .bind(provider.circuit_breaker_open_ms)
                .bind(provider.circuit_breaker_half_open_success_threshold as i64)
                .bind(now_ms)
                .bind(provider.id)
                .execute(pool)
                .await?;
                bump_stats_generation();
                Ok(())
            }
            Database::Postgres(pool) => {
                sqlx::query(
                    r#"
UPDATE upstream_providers
SET name = $1, provider_type = $2, enabled = $3, priority = $4, weight = $5, supports_include_usage = $6, websocket_enabled = $7, beta_features = $8, request_overrides_json = $9, key_selection_strategy = $10, max_attempts = $11, max_concurrency = $12, circuit_breaker_enabled = $13, circuit_breaker_failure_threshold = $14, circuit_breaker_open_ms = $15, circuit_breaker_half_open_success_threshold = $16, updated_at_ms = $17
WHERE id = $18
"#,
                )
                .bind(&provider.name)
                .bind(&provider.provider_type)
                .bind(provider.enabled)
                .bind(provider.priority)
                .bind(provider.weight)
                .bind(provider.supports_include_usage)
                .bind(provider.websocket_enabled)
                .bind(beta_features_to_json(&provider.beta_features))
                .bind(provider.request_overrides.to_storage())
                .bind(&provider.key_selection_strategy)
                .bind(provider.max_attempts)
                .bind(provider.max_concurrency)
                .bind(provider.circuit_breaker_enabled)
                .bind(provider.circuit_breaker_failure_threshold)
                .bind(provider.circuit_breaker_open_ms)
                .bind(provider.circuit_breaker_half_open_success_threshold)
                .bind(now_ms)
                .bind(provider.id)
                .execute(pool)
                .await?;
                bump_stats_generation();
                Ok(())
            }
        }
    }

    pub async fn list_provider_groups(&self) -> Result<Vec<ProviderGroup>, DbError> {
        let rows = match self {
            Database::Sqlite(pool) => {
                sqlx::query(
                    r#"
SELECT provider_groups.id, provider_groups.name, provider_groups.normalized_name,
       provider_groups.is_default, provider_groups.created_at_ms, provider_groups.updated_at_ms,
       (SELECT COUNT(*) FROM provider_group_providers membership WHERE membership.group_id = provider_groups.id) AS provider_count,
       (SELECT COUNT(*) FROM provider_group_api_keys membership WHERE membership.group_id = provider_groups.id) AS api_key_count
FROM provider_groups
ORDER BY provider_groups.is_default DESC, provider_groups.name ASC, provider_groups.id ASC
"#,
                )
                .fetch_all(pool)
                .await?
                .into_iter()
                .map(|row| ProviderGroup {
                    id: row.get::<i64, _>("id"),
                    name: row.get::<String, _>("name"),
                    normalized_name: row.get::<String, _>("normalized_name"),
                    is_default: row.get::<i64, _>("is_default") != 0,
                    provider_count: row.get::<i64, _>("provider_count"),
                    api_key_count: row.get::<i64, _>("api_key_count"),
                    created_at_ms: row.get::<i64, _>("created_at_ms"),
                    updated_at_ms: row.get::<i64, _>("updated_at_ms"),
                })
                .collect()
            }
            Database::Postgres(pool) => {
                sqlx::query(
                    r#"
SELECT provider_groups.id, provider_groups.name, provider_groups.normalized_name,
       provider_groups.is_default, provider_groups.created_at_ms, provider_groups.updated_at_ms,
       (SELECT COUNT(*) FROM provider_group_providers membership WHERE membership.group_id = provider_groups.id) AS provider_count,
       (SELECT COUNT(*) FROM provider_group_api_keys membership WHERE membership.group_id = provider_groups.id) AS api_key_count
FROM provider_groups
ORDER BY provider_groups.is_default DESC, provider_groups.name ASC, provider_groups.id ASC
"#,
                )
                .fetch_all(pool)
                .await?
                .into_iter()
                .map(|row| ProviderGroup {
                    id: row.get::<i64, _>("id"),
                    name: row.get::<String, _>("name"),
                    normalized_name: row.get::<String, _>("normalized_name"),
                    is_default: row.get::<bool, _>("is_default"),
                    provider_count: row.get::<i64, _>("provider_count"),
                    api_key_count: row.get::<i64, _>("api_key_count"),
                    created_at_ms: row.get::<i64, _>("created_at_ms"),
                    updated_at_ms: row.get::<i64, _>("updated_at_ms"),
                })
                .collect()
            }
        };
        Ok(rows)
    }

    pub async fn insert_provider_group(
        &self,
        name: &str,
        normalized_name: &str,
        now_ms: i64,
    ) -> Result<i64, DbError> {
        match self {
            Database::Sqlite(pool) => {
                let result = sqlx::query(
                    "INSERT INTO provider_groups (name, normalized_name, is_default, created_at_ms, updated_at_ms) VALUES (?, ?, 0, ?, ?)",
                )
                .bind(name)
                .bind(normalized_name)
                .bind(now_ms)
                .bind(now_ms)
                .execute(pool)
                .await?;
                Ok(result.last_insert_rowid())
            }
            Database::Postgres(pool) => {
                let row = sqlx::query(
                    "INSERT INTO provider_groups (name, normalized_name, is_default, created_at_ms, updated_at_ms) VALUES ($1, $2, FALSE, $3, $4) RETURNING id",
                )
                .bind(name)
                .bind(normalized_name)
                .bind(now_ms)
                .bind(now_ms)
                .fetch_one(pool)
                .await?;
                Ok(row.get::<i64, _>("id"))
            }
        }
    }

    pub async fn update_provider_group(
        &self,
        id: i64,
        name: &str,
        normalized_name: &str,
        now_ms: i64,
    ) -> Result<bool, DbError> {
        let affected = match self {
            Database::Sqlite(pool) => {
                sqlx::query(
                    "UPDATE provider_groups SET name = ?, normalized_name = ?, updated_at_ms = ? WHERE id = ? AND is_default = 0",
                )
                .bind(name)
                .bind(normalized_name)
                .bind(now_ms)
                .bind(id)
                .execute(pool)
                .await?
                .rows_affected()
            }
            Database::Postgres(pool) => {
                sqlx::query(
                    "UPDATE provider_groups SET name = $1, normalized_name = $2, updated_at_ms = $3 WHERE id = $4 AND is_default = FALSE",
                )
                .bind(name)
                .bind(normalized_name)
                .bind(now_ms)
                .bind(id)
                .execute(pool)
                .await?
                .rows_affected()
            }
        };
        Ok(affected > 0)
    }

    pub async fn delete_provider_group(&self, id: i64) -> Result<bool, DbError> {
        let affected = match self {
            Database::Sqlite(pool) => sqlx::query(
                "DELETE FROM provider_groups WHERE id = ? AND is_default = 0 AND NOT EXISTS (SELECT 1 FROM provider_group_providers WHERE group_id = ?) AND NOT EXISTS (SELECT 1 FROM provider_group_api_keys WHERE group_id = ?)",
            )
            .bind(id)
            .bind(id)
            .bind(id)
            .execute(pool)
            .await?
            .rows_affected(),
            Database::Postgres(pool) => sqlx::query(
                "DELETE FROM provider_groups WHERE id = $1 AND is_default = FALSE AND NOT EXISTS (SELECT 1 FROM provider_group_providers WHERE group_id = $1) AND NOT EXISTS (SELECT 1 FROM provider_group_api_keys WHERE group_id = $1)",
            )
            .bind(id)
            .execute(pool)
            .await?
            .rows_affected(),
        };
        Ok(affected > 0)
    }

    pub async fn list_provider_group_memberships(
        &self,
    ) -> Result<HashMap<i64, Vec<ProviderGroupMembership>>, DbError> {
        let mut out: HashMap<i64, Vec<ProviderGroupMembership>> = HashMap::new();
        match self {
            Database::Sqlite(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT membership.provider_id, membership.group_id, provider_groups.name AS group_name, membership.priority_override
FROM provider_group_providers membership
JOIN provider_groups ON provider_groups.id = membership.group_id
ORDER BY membership.provider_id ASC, provider_groups.name ASC, membership.group_id ASC
"#,
                )
                .fetch_all(pool)
                .await?;
                for row in rows {
                    out.entry(row.get::<i64, _>("provider_id"))
                        .or_default()
                        .push(ProviderGroupMembership {
                            group_id: row.get::<i64, _>("group_id"),
                            group_name: row.get::<String, _>("group_name"),
                            priority_override: row
                                .get::<Option<i64>, _>("priority_override")
                                .map(|value| value as i32),
                        });
                }
            }
            Database::Postgres(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT membership.provider_id, membership.group_id, provider_groups.name AS group_name, membership.priority_override
FROM provider_group_providers membership
JOIN provider_groups ON provider_groups.id = membership.group_id
ORDER BY membership.provider_id ASC, provider_groups.name ASC, membership.group_id ASC
"#,
                )
                .fetch_all(pool)
                .await?;
                for row in rows {
                    out.entry(row.get::<i64, _>("provider_id"))
                        .or_default()
                        .push(ProviderGroupMembership {
                            group_id: row.get::<i64, _>("group_id"),
                            group_name: row.get::<String, _>("group_name"),
                            priority_override: row.get::<Option<i32>, _>("priority_override"),
                        });
                }
            }
        }
        Ok(out)
    }

    pub async fn replace_provider_group_memberships(
        &self,
        provider_id: i64,
        groups: &[(i64, Option<i32>)],
        now_ms: i64,
    ) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                let mut tx = pool.begin().await?;
                sqlx::query("DELETE FROM provider_group_providers WHERE provider_id = ?")
                    .bind(provider_id)
                    .execute(&mut *tx)
                    .await?;
                for (group_id, priority_override) in groups {
                    sqlx::query(
                        "INSERT INTO provider_group_providers (group_id, provider_id, priority_override, created_at_ms, updated_at_ms) VALUES (?, ?, ?, ?, ?)",
                    )
                    .bind(group_id)
                    .bind(provider_id)
                    .bind(priority_override)
                    .bind(now_ms)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                }
                tx.commit().await?;
                self.refresh_compat_authorizations().await?;
            }
            Database::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                sqlx::query("DELETE FROM provider_group_providers WHERE provider_id = $1")
                    .bind(provider_id)
                    .execute(&mut *tx)
                    .await?;
                for (group_id, priority_override) in groups {
                    sqlx::query(
                        "INSERT INTO provider_group_providers (group_id, provider_id, priority_override, created_at_ms, updated_at_ms) VALUES ($1, $2, $3, $4, $5)",
                    )
                    .bind(group_id)
                    .bind(provider_id)
                    .bind(priority_override)
                    .bind(now_ms)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                }
                tx.commit().await?;
                self.refresh_compat_authorizations().await?;
            }
        }
        Ok(())
    }

    pub async fn replace_api_key_provider_groups(
        &self,
        api_key_id: i64,
        group_ids: &[i64],
        now_ms: i64,
    ) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                let mut tx = pool.begin().await?;
                sqlx::query("DELETE FROM provider_group_api_keys WHERE api_key_id = ?")
                    .bind(api_key_id)
                    .execute(&mut *tx)
                    .await?;
                for group_id in group_ids {
                    sqlx::query(
                        "INSERT INTO provider_group_api_keys (group_id, api_key_id, created_at_ms) VALUES (?, ?, ?)",
                    )
                    .bind(group_id)
                    .bind(api_key_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                }
                tx.commit().await?;
                self.refresh_compat_authorizations().await?;
            }
            Database::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                sqlx::query("DELETE FROM provider_group_api_keys WHERE api_key_id = $1")
                    .bind(api_key_id)
                    .execute(&mut *tx)
                    .await?;
                for group_id in group_ids {
                    sqlx::query(
                        "INSERT INTO provider_group_api_keys (group_id, api_key_id, created_at_ms) VALUES ($1, $2, $3)",
                    )
                    .bind(group_id)
                    .bind(api_key_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                }
                tx.commit().await?;
                self.refresh_compat_authorizations().await?;
            }
        }
        Ok(())
    }

    async fn list_api_key_provider_groups(
        &self,
        api_key_id: i64,
    ) -> Result<Vec<ProviderGroupRef>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT provider_groups.id AS group_id, provider_groups.name AS group_name
FROM provider_group_api_keys membership
JOIN provider_groups ON provider_groups.id = membership.group_id
WHERE membership.api_key_id = ?
ORDER BY provider_groups.name ASC, provider_groups.id ASC
"#,
                )
                .bind(api_key_id)
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| ProviderGroupRef {
                        id: row.get::<i64, _>("group_id"),
                        name: row.get::<String, _>("group_name"),
                    })
                    .collect())
            }
            Database::Postgres(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT provider_groups.id AS group_id, provider_groups.name AS group_name
FROM provider_group_api_keys membership
JOIN provider_groups ON provider_groups.id = membership.group_id
WHERE membership.api_key_id = $1
ORDER BY provider_groups.name ASC, provider_groups.id ASC
"#,
                )
                .bind(api_key_id)
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| ProviderGroupRef {
                        id: row.get::<i64, _>("group_id"),
                        name: row.get::<String, _>("group_name"),
                    })
                    .collect())
            }
        }
    }

    async fn list_all_api_key_provider_groups(
        &self,
    ) -> Result<HashMap<i64, Vec<ProviderGroupRef>>, DbError> {
        let mut out: HashMap<i64, Vec<ProviderGroupRef>> = HashMap::new();
        match self {
            Database::Sqlite(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT membership.api_key_id, provider_groups.id AS group_id, provider_groups.name AS group_name
FROM provider_group_api_keys membership
JOIN provider_groups ON provider_groups.id = membership.group_id
ORDER BY membership.api_key_id ASC, provider_groups.name ASC, provider_groups.id ASC
"#,
                )
                .fetch_all(pool)
                .await?;
                for row in rows {
                    out.entry(row.get::<i64, _>("api_key_id"))
                        .or_default()
                        .push(ProviderGroupRef {
                            id: row.get::<i64, _>("group_id"),
                            name: row.get::<String, _>("group_name"),
                        });
                }
            }
            Database::Postgres(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT membership.api_key_id, provider_groups.id AS group_id, provider_groups.name AS group_name
FROM provider_group_api_keys membership
JOIN provider_groups ON provider_groups.id = membership.group_id
ORDER BY membership.api_key_id ASC, provider_groups.name ASC, provider_groups.id ASC
"#,
                )
                .fetch_all(pool)
                .await?;
                for row in rows {
                    out.entry(row.get::<i64, _>("api_key_id"))
                        .or_default()
                        .push(ProviderGroupRef {
                            id: row.get::<i64, _>("group_id"),
                            name: row.get::<String, _>("group_name"),
                        });
                }
            }
        }
        Ok(out)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "insert path mirrors upstream_endpoints table columns for explicit SQL binding"
    )]
    pub async fn insert_upstream_endpoint(
        &self,
        provider_id: i64,
        name: &str,
        base_url: &str,
        enabled: bool,
        priority: i32,
        weight: i32,
        now_ms: i64,
    ) -> Result<i64, DbError> {
        match self {
            Database::Sqlite(pool) => {
                let res = sqlx::query(
                    r#"
INSERT INTO upstream_endpoints (provider_id, name, base_url, enabled, priority, weight, created_at_ms, updated_at_ms)
VALUES (?, ?, ?, ?, ?, ?, ?, ?)
"#,
                )
                .bind(provider_id)
                .bind(name)
                .bind(base_url)
                .bind(if enabled { 1_i64 } else { 0_i64 })
                .bind(priority as i64)
                .bind(weight as i64)
                .bind(now_ms)
                .bind(now_ms)
                .execute(pool)
                .await?;
                Ok(res.last_insert_rowid())
            }
            Database::Postgres(pool) => {
                let row = sqlx::query(
                    r#"
INSERT INTO upstream_endpoints (provider_id, name, base_url, enabled, priority, weight, created_at_ms, updated_at_ms)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
RETURNING id
"#,
                )
                .bind(provider_id)
                .bind(name)
                .bind(base_url)
                .bind(enabled)
                .bind(priority)
                .bind(weight)
                .bind(now_ms)
                .bind(now_ms)
                .fetch_one(pool)
                .await?;
                Ok(row.get::<i64, _>("id"))
            }
        }
    }

    pub async fn list_upstream_endpoints_by_provider(
        &self,
        provider_id: i64,
    ) -> Result<Vec<UpstreamEndpoint>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, provider_id, name, base_url, enabled, priority, weight
FROM upstream_endpoints
WHERE provider_id = ?
ORDER BY priority ASC, id ASC
"#,
                )
                .bind(provider_id)
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| UpstreamEndpoint {
                        id: row.get::<i64, _>("id"),
                        provider_id: row.get::<i64, _>("provider_id"),
                        name: row.get::<String, _>("name"),
                        base_url: row.get::<String, _>("base_url"),
                        enabled: row.get::<i64, _>("enabled") != 0,
                        priority: row.get::<i64, _>("priority") as i32,
                        weight: row.get::<i64, _>("weight") as i32,
                    })
                    .collect())
            }
            Database::Postgres(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, provider_id, name, base_url, enabled, priority, weight
FROM upstream_endpoints
WHERE provider_id = $1
ORDER BY priority ASC, id ASC
"#,
                )
                .bind(provider_id)
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| UpstreamEndpoint {
                        id: row.get::<i64, _>("id"),
                        provider_id: row.get::<i64, _>("provider_id"),
                        name: row.get::<String, _>("name"),
                        base_url: row.get::<String, _>("base_url"),
                        enabled: row.get::<bool, _>("enabled"),
                        priority: row.get::<i32, _>("priority"),
                        weight: row.get::<i32, _>("weight"),
                    })
                    .collect())
            }
        }
    }

    pub async fn update_upstream_endpoint(
        &self,
        endpoint: &UpstreamEndpoint,
        now_ms: i64,
    ) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                sqlx::query(
                    r#"
UPDATE upstream_endpoints
SET name = ?, base_url = ?, enabled = ?, priority = ?, weight = ?, updated_at_ms = ?
WHERE id = ?
"#,
                )
                .bind(&endpoint.name)
                .bind(&endpoint.base_url)
                .bind(if endpoint.enabled { 1_i64 } else { 0_i64 })
                .bind(endpoint.priority as i64)
                .bind(endpoint.weight as i64)
                .bind(now_ms)
                .bind(endpoint.id)
                .execute(pool)
                .await?;
                Ok(())
            }
            Database::Postgres(pool) => {
                sqlx::query(
                    r#"
UPDATE upstream_endpoints
SET name = $1, base_url = $2, enabled = $3, priority = $4, weight = $5, updated_at_ms = $6
WHERE id = $7
"#,
                )
                .bind(&endpoint.name)
                .bind(&endpoint.base_url)
                .bind(endpoint.enabled)
                .bind(endpoint.priority)
                .bind(endpoint.weight)
                .bind(now_ms)
                .bind(endpoint.id)
                .execute(pool)
                .await?;
                Ok(())
            }
        }
    }

    pub async fn delete_upstream_endpoint(&self, id: i64) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                sqlx::query("DELETE FROM upstream_endpoints WHERE id = ?")
                    .bind(id)
                    .execute(pool)
                    .await?;
                Ok(())
            }
            Database::Postgres(pool) => {
                sqlx::query("DELETE FROM upstream_endpoints WHERE id = $1")
                    .bind(id)
                    .execute(pool)
                    .await?;
                Ok(())
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "insert path mirrors upstream_keys table columns and encrypt context"
    )]
    pub async fn insert_upstream_key(
        &self,
        master_key: &str,
        provider_id: i64,
        name: &str,
        secret_plaintext: &str,
        enabled: bool,
        priority: i32,
        weight: i32,
        now_ms: i64,
    ) -> Result<i64, DbError> {
        let secret_enc = crypto::encrypt_secret(master_key, secret_plaintext)
            .map_err(|e| DbError::new(format!("encrypt upstream key failed: {e}")))?;

        match self {
            Database::Sqlite(pool) => {
                let res = sqlx::query(
                    r#"
INSERT INTO upstream_keys (provider_id, name, secret_enc, enabled, priority, weight, created_at_ms, updated_at_ms)
VALUES (?, ?, ?, ?, ?, ?, ?, ?)
"#,
                )
                .bind(provider_id)
                .bind(name)
                .bind(secret_enc)
                .bind(if enabled { 1_i64 } else { 0_i64 })
                .bind(priority as i64)
                .bind(weight as i64)
                .bind(now_ms)
                .bind(now_ms)
                .execute(pool)
                .await?;
                Ok(res.last_insert_rowid())
            }
            Database::Postgres(pool) => {
                let row = sqlx::query(
                    r#"
INSERT INTO upstream_keys (provider_id, name, secret_enc, enabled, priority, weight, created_at_ms, updated_at_ms)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
RETURNING id
"#,
                )
                .bind(provider_id)
                .bind(name)
                .bind(secret_enc)
                .bind(enabled)
                .bind(priority)
                .bind(weight)
                .bind(now_ms)
                .bind(now_ms)
                .fetch_one(pool)
                .await?;
                Ok(row.get::<i64, _>("id"))
            }
        }
    }

    pub async fn list_upstream_keys_meta_by_provider(
        &self,
        provider_id: i64,
    ) -> Result<Vec<UpstreamKeyMeta>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, provider_id, name, enabled, priority, weight
FROM upstream_keys
WHERE provider_id = ?
ORDER BY priority ASC, id ASC
"#,
                )
                .bind(provider_id)
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| UpstreamKeyMeta {
                        id: row.get::<i64, _>("id"),
                        provider_id: row.get::<i64, _>("provider_id"),
                        name: row.get::<String, _>("name"),
                        enabled: row.get::<i64, _>("enabled") != 0,
                        priority: row.get::<i64, _>("priority") as i32,
                        weight: row.get::<i64, _>("weight") as i32,
                    })
                    .collect())
            }
            Database::Postgres(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, provider_id, name, enabled, priority, weight
FROM upstream_keys
WHERE provider_id = $1
ORDER BY priority ASC, id ASC
"#,
                )
                .bind(provider_id)
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| UpstreamKeyMeta {
                        id: row.get::<i64, _>("id"),
                        provider_id: row.get::<i64, _>("provider_id"),
                        name: row.get::<String, _>("name"),
                        enabled: row.get::<bool, _>("enabled"),
                        priority: row.get::<i32, _>("priority"),
                        weight: row.get::<i32, _>("weight"),
                    })
                    .collect())
            }
        }
    }

    #[cfg(test)]
    pub async fn list_upstream_keys_meta(&self) -> Result<Vec<UpstreamKeyMeta>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, provider_id, name, enabled, priority, weight
FROM upstream_keys
ORDER BY provider_id ASC, priority ASC, id ASC
"#,
                )
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| UpstreamKeyMeta {
                        id: row.get::<i64, _>("id"),
                        provider_id: row.get::<i64, _>("provider_id"),
                        name: row.get::<String, _>("name"),
                        enabled: row.get::<i64, _>("enabled") != 0,
                        priority: row.get::<i64, _>("priority") as i32,
                        weight: row.get::<i64, _>("weight") as i32,
                    })
                    .collect())
            }
            Database::Postgres(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, provider_id, name, enabled, priority, weight
FROM upstream_keys
ORDER BY provider_id ASC, priority ASC, id ASC
"#,
                )
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| UpstreamKeyMeta {
                        id: row.get::<i64, _>("id"),
                        provider_id: row.get::<i64, _>("provider_id"),
                        name: row.get::<String, _>("name"),
                        enabled: row.get::<bool, _>("enabled"),
                        priority: row.get::<i32, _>("priority"),
                        weight: row.get::<i32, _>("weight"),
                    })
                    .collect())
            }
        }
    }

    pub async fn update_upstream_key(
        &self,
        master_key: &str,
        key: &UpstreamKey,
        now_ms: i64,
    ) -> Result<(), DbError> {
        let secret_enc = crypto::encrypt_secret(master_key, &key.secret)
            .map_err(|e| DbError::new(format!("encrypt upstream key failed: {e}")))?;

        match self {
            Database::Sqlite(pool) => {
                sqlx::query(
                    r#"
UPDATE upstream_keys
SET name = ?, secret_enc = ?, enabled = ?, priority = ?, weight = ?, updated_at_ms = ?
WHERE id = ?
"#,
                )
                .bind(&key.name)
                .bind(secret_enc)
                .bind(if key.enabled { 1_i64 } else { 0_i64 })
                .bind(key.priority as i64)
                .bind(key.weight as i64)
                .bind(now_ms)
                .bind(key.id)
                .execute(pool)
                .await?;
                Ok(())
            }
            Database::Postgres(pool) => {
                sqlx::query(
                    r#"
UPDATE upstream_keys
SET name = $1, secret_enc = $2, enabled = $3, priority = $4, weight = $5, updated_at_ms = $6
WHERE id = $7
"#,
                )
                .bind(&key.name)
                .bind(secret_enc)
                .bind(key.enabled)
                .bind(key.priority)
                .bind(key.weight)
                .bind(now_ms)
                .bind(key.id)
                .execute(pool)
                .await?;
                Ok(())
            }
        }
    }

    pub async fn upsert_model_route(
        &self,
        model_name: &str,
        enabled: bool,
        provider_ids: &[i64],
        now_ms: i64,
    ) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                upsert_model_route_sqlite(pool, model_name, enabled, provider_ids, now_ms).await
            }
            Database::Postgres(pool) => {
                upsert_model_route_postgres(pool, model_name, enabled, provider_ids, now_ms).await
            }
        }
    }

    pub async fn insert_model_price(
        &self,
        provider_id: Option<i64>,
        model_name: &str,
        price_data_json: &str,
        now_ms: i64,
    ) -> Result<i64, DbError> {
        let normalized_json = normalize_model_price_data(price_data_json)?;

        let id = match self {
            Database::Sqlite(pool) => {
                insert_model_price_sqlite(pool, provider_id, model_name, &normalized_json, now_ms)
                    .await
            }
            Database::Postgres(pool) => {
                insert_model_price_postgres(pool, provider_id, model_name, &normalized_json, now_ms)
                    .await
            }
        }?;
        bump_stats_generation();
        Ok(id)
    }

    pub async fn update_model_price(
        &self,
        price_id: i64,
        price_data_json: &str,
        now_ms: i64,
    ) -> Result<Option<i64>, DbError> {
        let normalized_json = normalize_model_price_data(price_data_json)?;
        let res = match self {
            Database::Sqlite(pool) => {
                update_model_price_sqlite(pool, price_id, &normalized_json, now_ms).await
            }
            Database::Postgres(pool) => {
                update_model_price_postgres(pool, price_id, &normalized_json, now_ms).await
            }
        }?;
        bump_stats_generation();
        Ok(res)
    }

    pub async fn deactivate_model_price(
        &self,
        price_id: i64,
        now_ms: i64,
    ) -> Result<Option<ModelPrice>, DbError> {
        let res = match self {
            Database::Sqlite(pool) => deactivate_model_price_sqlite(pool, price_id, now_ms).await,
            Database::Postgres(pool) => {
                deactivate_model_price_postgres(pool, price_id, now_ms).await
            }
        }?;
        bump_stats_generation();
        Ok(res)
    }

    pub async fn list_stats_daily_by_date(
        &self,
        date: &str,
    ) -> Result<Vec<StatsDailyRow>, DbError> {
        match self {
            Database::Sqlite(pool) => list_stats_daily_by_date_sqlite(pool, date).await,
            Database::Postgres(pool) => list_stats_daily_by_date_postgres(pool, date).await,
        }
    }

    pub async fn upsert_stats_daily(&self, rows: &[StatsDailyRow]) -> Result<(), DbError> {
        let res = match self {
            Database::Sqlite(pool) => upsert_stats_daily_sqlite(pool, rows).await,
            Database::Postgres(pool) => upsert_stats_daily_postgres(pool, rows).await,
        };
        if res.is_ok() && !rows.is_empty() {
            bump_stats_generation();
        }
        res
    }

    pub async fn list_stats_daily_range(
        &self,
        api_key_id: i64,
        start_date: &str,
        end_date: &str,
    ) -> Result<Vec<StatsDailyRow>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                list_stats_daily_range_sqlite(pool, api_key_id, start_date, end_date).await
            }
            Database::Postgres(pool) => {
                list_stats_daily_range_postgres(pool, api_key_id, start_date, end_date).await
            }
        }
    }

    pub async fn insert_request_logs(&self, rows: &[RequestLogRow]) -> Result<(), DbError> {
        let res = match self {
            Database::Sqlite(pool) => insert_request_logs_sqlite(pool, rows).await,
            Database::Postgres(pool) => insert_request_logs_postgres(pool, rows).await,
        };
        if res.is_ok() && !rows.is_empty() {
            bump_stats_generation();
        }
        res
    }

    pub async fn insert_stats_events(&self, rows: &[StatsEventRow]) -> Result<(), DbError> {
        let res = match self {
            Database::Sqlite(pool) => insert_stats_events_sqlite(pool, rows).await,
            Database::Postgres(pool) => insert_stats_events_postgres(pool, rows).await,
        };
        if res.is_ok() && !rows.is_empty() {
            bump_stats_generation();
        }
        res
    }

    /// Unified single-pass aggregation over `stats_events` for `/api/v1/stats/overview`.
    /// Replaces 5 separate range scans and 85k-row LEFT JOINs with one atomic grouped scan.
    pub async fn aggregate_stats_overview_cube(
        &self,
        time_from_ms: i64,
        time_to_ms: i64,
        interval_ms: i64,
    ) -> Result<Vec<StatsOverviewCubeRow>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                aggregate_stats_overview_cube_sqlite(pool, time_from_ms, time_to_ms, interval_ms)
                    .await
            }
            Database::Postgres(pool) => {
                aggregate_stats_overview_cube_postgres(pool, time_from_ms, time_to_ms, interval_ms)
                    .await
            }
        }
    }

    /// Aggregate the whole window in one query, grouping by Beijing-aligned buckets.
    #[cfg(test)]
    pub async fn aggregate_stats_series(
        &self,
        time_from_ms: i64,
        time_to_ms: i64,
        interval_ms: i64,
    ) -> Result<Vec<(i64, StatsOverviewAggRow)>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                aggregate_stats_series_sqlite(pool, time_from_ms, time_to_ms, interval_ms).await
            }
            Database::Postgres(pool) => {
                aggregate_stats_series_postgres(pool, time_from_ms, time_to_ms, interval_ms).await
            }
        }
    }

    #[cfg(test)]
    pub async fn aggregate_stats_series_cost_groups(
        &self,
        time_from_ms: i64,
        time_to_ms: i64,
        interval_ms: i64,
    ) -> Result<Vec<StatsSeriesCostGroupRow>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                aggregate_stats_series_cost_groups_sqlite(
                    pool,
                    time_from_ms,
                    time_to_ms,
                    interval_ms,
                )
                .await
            }
            Database::Postgres(pool) => {
                aggregate_stats_series_cost_groups_postgres(
                    pool,
                    time_from_ms,
                    time_to_ms,
                    interval_ms,
                )
                .await
            }
        }
    }

    #[cfg(test)]
    pub async fn aggregate_stats_api_key_breakdown(
        &self,
        time_from_ms: i64,
        time_to_ms: i64,
    ) -> Result<Vec<StatsApiKeyBreakdownRow>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                aggregate_stats_api_key_breakdown_sqlite(pool, time_from_ms, time_to_ms).await
            }
            Database::Postgres(pool) => {
                aggregate_stats_api_key_breakdown_postgres(pool, time_from_ms, time_to_ms).await
            }
        }
    }

    #[cfg(test)]
    pub async fn aggregate_stats_events_range(
        &self,
        time_from_ms: i64,
        time_to_ms: i64,
    ) -> Result<StatsOverviewAggRow, DbError> {
        match self {
            Database::Sqlite(pool) => {
                aggregate_stats_events_range_sqlite(pool, time_from_ms, time_to_ms).await
            }
            Database::Postgres(pool) => {
                aggregate_stats_events_range_postgres(pool, time_from_ms, time_to_ms).await
            }
        }
    }

    #[cfg(test)]
    pub async fn aggregate_pricing_usage_groups(
        &self,
        time_from_ms: i64,
        time_to_ms: i64,
    ) -> Result<Vec<PricingUsageGroupRow>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                aggregate_pricing_usage_groups_sqlite(pool, time_from_ms, time_to_ms).await
            }
            Database::Postgres(pool) => {
                aggregate_pricing_usage_groups_postgres(pool, time_from_ms, time_to_ms).await
            }
        }
    }

    pub async fn aggregate_stats_usage_breakdown(
        &self,
        time_from_ms: i64,
        time_to_ms: i64,
        include_missing_usage: bool,
    ) -> Result<Vec<StatsUsageBreakdownRow>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                aggregate_stats_usage_breakdown_sqlite(
                    pool,
                    time_from_ms,
                    time_to_ms,
                    include_missing_usage,
                )
                .await
            }
            Database::Postgres(pool) => {
                aggregate_stats_usage_breakdown_postgres(
                    pool,
                    time_from_ms,
                    time_to_ms,
                    include_missing_usage,
                )
                .await
            }
        }
    }

    pub async fn aggregate_stats_provider_usage_totals(
        &self,
    ) -> Result<Vec<StatsProviderUsageTotalsRow>, DbError> {
        match self {
            Database::Sqlite(pool) => aggregate_stats_provider_usage_totals_sqlite(pool).await,
            Database::Postgres(pool) => aggregate_stats_provider_usage_totals_postgres(pool).await,
        }
    }

    pub async fn aggregate_stats_upstream_key_usage_totals(
        &self,
        provider_id: i64,
    ) -> Result<Vec<StatsUpstreamKeyUsageRow>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                aggregate_stats_upstream_key_usage_totals_sqlite(pool, provider_id).await
            }
            Database::Postgres(pool) => {
                aggregate_stats_upstream_key_usage_totals_postgres(pool, provider_id).await
            }
        }
    }

    pub async fn model_prices_table_stamp(&self) -> Result<(i64, i64), DbError> {
        match self {
            Database::Sqlite(pool) => {
                let row = sqlx::query(
                    "SELECT COUNT(*) AS cnt, COALESCE(MAX(id), 0) AS max_id FROM model_prices",
                )
                .fetch_one(pool)
                .await?;
                Ok((row.get("cnt"), row.get("max_id")))
            }
            Database::Postgres(pool) => {
                let row = sqlx::query(
                    "SELECT COUNT(*)::BIGINT AS cnt, COALESCE(MAX(id), 0)::BIGINT AS max_id FROM model_prices",
                )
                .fetch_one(pool)
                .await?;
                Ok((row.get("cnt"), row.get("max_id")))
            }
        }
    }

    pub async fn list_incomplete_price_version_ids(&self) -> Result<Vec<i64>, DbError> {
        const FILTER_SQL: &str = r#"
SELECT id, price_data_json
FROM model_prices
WHERE price_data_json NOT LIKE '%"input_tokens"%'
   OR price_data_json NOT LIKE '%"output_tokens"%'
   OR price_data_json NOT LIKE '%"cache_read_input_tokens"%'
   OR price_data_json NOT LIKE '%"cache_creation_input_tokens"%'
   OR price_data_json LIKE '%"tiers":[%'
ORDER BY id ASC
"#;
        let pairs: Vec<(i64, String)> = match self {
            Database::Sqlite(pool) => sqlx::query(FILTER_SQL)
                .fetch_all(pool)
                .await?
                .into_iter()
                .map(|r| (r.get("id"), r.get("price_data_json")))
                .collect(),
            Database::Postgres(pool) => sqlx::query(FILTER_SQL)
                .fetch_all(pool)
                .await?
                .into_iter()
                .map(|r| (r.get("id"), r.get("price_data_json")))
                .collect(),
        };
        let mut out = Vec::new();
        for (id, raw) in pairs {
            let is_complete = parse_model_price_data(&raw)
                .ok()
                .is_some_and(|card| card.validate_complete().is_ok());
            if !is_complete {
                out.push(id);
            }
        }
        Ok(out)
    }

    #[cfg(test)]
    pub async fn list_pricing_reconciliation_keys(
        &self,
        time_from_ms: i64,
        time_to_ms: i64,
    ) -> Result<Vec<PricingReconciliationKeyRow>, DbError> {
        let incomplete_ids = self.list_incomplete_price_version_ids().await?;
        self.list_pricing_reconciliation_keys_with_incomplete(
            time_from_ms,
            time_to_ms,
            &incomplete_ids,
        )
        .await
    }

    pub async fn list_pricing_reconciliation_keys_with_incomplete(
        &self,
        time_from_ms: i64,
        time_to_ms: i64,
        incomplete_version_ids: &[i64],
    ) -> Result<Vec<PricingReconciliationKeyRow>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                list_pricing_reconciliation_keys_sqlite(
                    pool,
                    time_from_ms,
                    time_to_ms,
                    incomplete_version_ids,
                )
                .await
            }
            Database::Postgres(pool) => {
                list_pricing_reconciliation_keys_postgres(
                    pool,
                    time_from_ms,
                    time_to_ms,
                    incomplete_version_ids,
                )
                .await
            }
        }
    }

    pub async fn rebind_pricing_usage_group(
        &self,
        key: &PricingReconciliationKeyRow,
        price: &PriceVersion,
        time_from_ms: i64,
        time_to_ms: i64,
    ) -> Result<u64, DbError> {
        let affected = match self {
            Database::Sqlite(pool) => {
                rebind_pricing_usage_group_sqlite(pool, key, price, time_from_ms, time_to_ms).await
            }
            Database::Postgres(pool) => {
                rebind_pricing_usage_group_postgres(pool, key, price, time_from_ms, time_to_ms)
                    .await
            }
        }?;
        if affected > 0 {
            bump_stats_generation();
        }
        Ok(affected)
    }

    pub async fn list_price_versions(&self, ids: &[i64]) -> Result<Vec<PriceVersion>, DbError> {
        match self {
            Database::Sqlite(pool) => list_price_versions_sqlite(pool, ids).await,
            Database::Postgres(pool) => list_price_versions_postgres(pool, ids).await,
        }
    }

    pub async fn delete_request_logs_before(
        &self,
        cutoff_time_ms: i64,
        limit: i64,
    ) -> Result<u64, DbError> {
        let deleted = match self {
            Database::Sqlite(pool) => {
                delete_request_logs_before_sqlite(pool, cutoff_time_ms, limit).await
            }
            Database::Postgres(pool) => {
                delete_request_logs_before_postgres(pool, cutoff_time_ms, limit).await
            }
        }?;
        if deleted > 0 {
            bump_stats_generation();
        }
        Ok(deleted)
    }

    pub async fn delete_stats_events_before(
        &self,
        cutoff_time_ms: i64,
        limit: i64,
    ) -> Result<u64, DbError> {
        let deleted = match self {
            Database::Sqlite(pool) => {
                delete_stats_events_before_sqlite(pool, cutoff_time_ms, limit).await
            }
            Database::Postgres(pool) => {
                delete_stats_events_before_postgres(pool, cutoff_time_ms, limit).await
            }
        }?;
        if deleted > 0 {
            bump_stats_generation();
        }
        Ok(deleted)
    }

    pub async fn list_request_logs_before(
        &self,
        cutoff_time_ms: i64,
        limit: i64,
    ) -> Result<Vec<RequestLogRow>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                list_request_logs_before_sqlite(pool, cutoff_time_ms, limit).await
            }
            Database::Postgres(pool) => {
                list_request_logs_before_postgres(pool, cutoff_time_ms, limit).await
            }
        }
    }

    pub async fn delete_stats_daily_before(
        &self,
        cutoff_date: &str,
        limit: i64,
    ) -> Result<u64, DbError> {
        match self {
            Database::Sqlite(pool) => {
                delete_stats_daily_before_sqlite(pool, cutoff_date, limit).await
            }
            Database::Postgres(pool) => {
                delete_stats_daily_before_postgres(pool, cutoff_date, limit).await
            }
        }
    }

    pub async fn list_request_logs(
        &self,
        page: i64,
        page_size: i64,
        filter: &RequestLogFilter,
    ) -> Result<Vec<RequestLogRow>, DbError> {
        let page = page.max(1);
        let page_size = page_size.clamp(1, 200);
        let offset = (page - 1) * page_size;

        match self {
            Database::Sqlite(pool) => {
                list_request_logs_sqlite(pool, offset, page_size, filter).await
            }
            Database::Postgres(pool) => {
                list_request_logs_postgres(pool, offset, page_size, filter).await
            }
        }
    }

    pub async fn list_upstream_providers(&self) -> Result<Vec<UpstreamProvider>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, name, provider_type, enabled, priority, weight, supports_include_usage, websocket_enabled, beta_features, request_overrides_json, key_selection_strategy, max_attempts, max_concurrency, circuit_breaker_enabled, circuit_breaker_failure_threshold, circuit_breaker_open_ms, circuit_breaker_half_open_success_threshold
FROM upstream_providers
ORDER BY priority ASC, id ASC
"#,
                )
                .fetch_all(pool)
                .await?;

                Ok(rows
                    .into_iter()
                    .map(|row| UpstreamProvider {
                        request_timeout_ms: None,
                        endpoint_failover: true,
                        proxy_url: None,
                        cost_multiplier: None,
                        id: row.get::<i64, _>("id"),
                        name: row.get::<String, _>("name"),
                        provider_type: row.get::<String, _>("provider_type"),
                        enabled: row.get::<i64, _>("enabled") != 0,
                        priority: row.get::<i64, _>("priority") as i32,
                        weight: row.get::<i64, _>("weight") as i32,
                        supports_include_usage: row.get::<i64, _>("supports_include_usage") != 0,
                        websocket_enabled: row.get::<i64, _>("websocket_enabled") != 0,
                        beta_features: beta_features_from_json(
                            &row.get::<String, _>("beta_features"),
                        ),
                        request_overrides: crate::request_overrides::RequestOverrides::from_storage(
                            &row.get::<String, _>("request_overrides_json"),
                        ),
                        key_selection_strategy: row.get::<String, _>("key_selection_strategy"),
                        max_attempts: row.get::<i64, _>("max_attempts") as i32,
                        max_concurrency: row
                            .get::<Option<i64>, _>("max_concurrency")
                            .map(|value| value as i32),
                        circuit_breaker_enabled: row.get::<i64, _>("circuit_breaker_enabled") != 0,
                        circuit_breaker_failure_threshold: row
                            .get::<i64, _>("circuit_breaker_failure_threshold")
                            as i32,
                        circuit_breaker_open_ms: row.get::<i64, _>("circuit_breaker_open_ms"),
                        circuit_breaker_half_open_success_threshold: row
                            .get::<i64, _>("circuit_breaker_half_open_success_threshold")
                            as i32,
                    })
                    .collect())
            }
            Database::Postgres(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, name, provider_type, enabled, priority, weight, supports_include_usage, websocket_enabled, beta_features, request_overrides_json, key_selection_strategy, max_attempts, max_concurrency, circuit_breaker_enabled, circuit_breaker_failure_threshold, circuit_breaker_open_ms, circuit_breaker_half_open_success_threshold
FROM upstream_providers
ORDER BY priority ASC, id ASC
"#,
                )
                .fetch_all(pool)
                .await?;

                Ok(rows
                    .into_iter()
                    .map(|row| UpstreamProvider {
                        request_timeout_ms: None,
                        endpoint_failover: true,
                        proxy_url: None,
                        cost_multiplier: None,
                        id: row.get::<i64, _>("id"),
                        name: row.get::<String, _>("name"),
                        provider_type: row.get::<String, _>("provider_type"),
                        enabled: row.get::<bool, _>("enabled"),
                        priority: row.get::<i32, _>("priority"),
                        weight: row.get::<i32, _>("weight"),
                        supports_include_usage: row.get::<bool, _>("supports_include_usage"),
                        websocket_enabled: row.get::<bool, _>("websocket_enabled"),
                        beta_features: beta_features_from_json(
                            &row.get::<String, _>("beta_features"),
                        ),
                        request_overrides: crate::request_overrides::RequestOverrides::from_storage(
                            &row.get::<String, _>("request_overrides_json"),
                        ),
                        key_selection_strategy: row.get::<String, _>("key_selection_strategy"),
                        max_attempts: row.get::<i32, _>("max_attempts"),
                        max_concurrency: row.get::<Option<i32>, _>("max_concurrency"),
                        circuit_breaker_enabled: row.get::<bool, _>("circuit_breaker_enabled"),
                        circuit_breaker_failure_threshold: row
                            .get::<i32, _>("circuit_breaker_failure_threshold"),
                        circuit_breaker_open_ms: row.get::<i64, _>("circuit_breaker_open_ms"),
                        circuit_breaker_half_open_success_threshold: row
                            .get::<i32, _>("circuit_breaker_half_open_success_threshold"),
                    })
                    .collect())
            }
        }
    }

    pub async fn list_upstream_endpoints(&self) -> Result<Vec<UpstreamEndpoint>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, provider_id, name, base_url, enabled, priority, weight
FROM upstream_endpoints
ORDER BY provider_id ASC, priority ASC, id ASC
"#,
                )
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| UpstreamEndpoint {
                        id: row.get::<i64, _>("id"),
                        provider_id: row.get::<i64, _>("provider_id"),
                        name: row.get::<String, _>("name"),
                        base_url: row.get::<String, _>("base_url"),
                        enabled: row.get::<i64, _>("enabled") != 0,
                        priority: row.get::<i64, _>("priority") as i32,
                        weight: row.get::<i64, _>("weight") as i32,
                    })
                    .collect())
            }
            Database::Postgres(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, provider_id, name, base_url, enabled, priority, weight
FROM upstream_endpoints
ORDER BY provider_id ASC, priority ASC, id ASC
"#,
                )
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| UpstreamEndpoint {
                        id: row.get::<i64, _>("id"),
                        provider_id: row.get::<i64, _>("provider_id"),
                        name: row.get::<String, _>("name"),
                        base_url: row.get::<String, _>("base_url"),
                        enabled: row.get::<bool, _>("enabled"),
                        priority: row.get::<i32, _>("priority"),
                        weight: row.get::<i32, _>("weight"),
                    })
                    .collect())
            }
        }
    }

    pub async fn list_upstream_keys(&self, master_key: &str) -> Result<Vec<UpstreamKey>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, provider_id, name, secret_enc, enabled, priority, weight
FROM upstream_keys
ORDER BY provider_id ASC, priority ASC, id ASC
"#,
                )
                .fetch_all(pool)
                .await?;

                let mut out = Vec::with_capacity(rows.len());
                for row in rows {
                    let secret_enc = row.get::<String, _>("secret_enc");
                    let secret = crypto::decrypt_secret(master_key, &secret_enc)
                        .map_err(|e| DbError::new(format!("decrypt upstream key failed: {e}")))?;

                    out.push(UpstreamKey {
                        id: row.get::<i64, _>("id"),
                        provider_id: row.get::<i64, _>("provider_id"),
                        name: row.get::<String, _>("name"),
                        secret,
                        enabled: row.get::<i64, _>("enabled") != 0,
                        priority: row.get::<i64, _>("priority") as i32,
                        weight: row.get::<i64, _>("weight") as i32,
                    });
                }
                Ok(out)
            }
            Database::Postgres(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, provider_id, name, secret_enc, enabled, priority, weight
FROM upstream_keys
ORDER BY provider_id ASC, priority ASC, id ASC
"#,
                )
                .fetch_all(pool)
                .await?;

                let mut out = Vec::with_capacity(rows.len());
                for row in rows {
                    let secret_enc = row.get::<String, _>("secret_enc");
                    let secret = crypto::decrypt_secret(master_key, &secret_enc)
                        .map_err(|e| DbError::new(format!("decrypt upstream key failed: {e}")))?;

                    out.push(UpstreamKey {
                        id: row.get::<i64, _>("id"),
                        provider_id: row.get::<i64, _>("provider_id"),
                        name: row.get::<String, _>("name"),
                        secret,
                        enabled: row.get::<bool, _>("enabled"),
                        priority: row.get::<i32, _>("priority"),
                        weight: row.get::<i32, _>("weight"),
                    });
                }
                Ok(out)
            }
        }
    }

    pub async fn list_model_routes(&self) -> Result<Vec<ModelRoute>, DbError> {
        match self {
            Database::Sqlite(pool) => list_model_routes_sqlite(pool).await,
            Database::Postgres(pool) => list_model_routes_postgres(pool).await,
        }
    }

    pub async fn delete_upstream_key(&self, id: i64) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                sqlx::query("DELETE FROM upstream_keys WHERE id = ?")
                    .bind(id)
                    .execute(pool)
                    .await?;
                Ok(())
            }
            Database::Postgres(pool) => {
                sqlx::query("DELETE FROM upstream_keys WHERE id = $1")
                    .bind(id)
                    .execute(pool)
                    .await?;
                Ok(())
            }
        }
    }

    pub async fn list_provider_models_by_provider(
        &self,
        provider_id: i64,
    ) -> Result<Vec<ProviderModel>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, provider_id, upstream_model, alias, enabled, available, responses_via_chat_enabled, messages_via_chat_enabled, messages_via_responses_enabled, created_at_ms, updated_at_ms
FROM provider_models
WHERE provider_id = ?
ORDER BY upstream_model ASC, id ASC
"#,
                )
                .bind(provider_id)
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| ProviderModel {
                        id: row.get::<i64, _>("id"),
                        provider_id: row.get::<i64, _>("provider_id"),
                        upstream_model: row.get::<String, _>("upstream_model"),
                        alias: row.get::<Option<String>, _>("alias"),
                        enabled: row.get::<i64, _>("enabled") != 0,
                        available: row.get::<i64, _>("available") != 0,
                        responses_via_chat_enabled: row.get::<i64, _>("responses_via_chat_enabled")
                            != 0,
                        messages_via_chat_enabled: row.get::<i64, _>("messages_via_chat_enabled")
                            != 0,
                        messages_via_responses_enabled: row
                            .get::<i64, _>("messages_via_responses_enabled")
                            != 0,
                        created_at_ms: row.get::<i64, _>("created_at_ms"),
                        updated_at_ms: row.get::<i64, _>("updated_at_ms"),
                    })
                    .collect())
            }
            Database::Postgres(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, provider_id, upstream_model, alias, enabled, available, responses_via_chat_enabled, messages_via_chat_enabled, messages_via_responses_enabled, created_at_ms, updated_at_ms
FROM provider_models
WHERE provider_id = $1
ORDER BY upstream_model ASC, id ASC
"#,
                )
                .bind(provider_id)
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| ProviderModel {
                        id: row.get::<i64, _>("id"),
                        provider_id: row.get::<i64, _>("provider_id"),
                        upstream_model: row.get::<String, _>("upstream_model"),
                        alias: row.get::<Option<String>, _>("alias"),
                        enabled: row.get::<bool, _>("enabled"),
                        available: row.get::<bool, _>("available"),
                        responses_via_chat_enabled: row
                            .get::<bool, _>("responses_via_chat_enabled"),
                        messages_via_chat_enabled: row.get::<bool, _>("messages_via_chat_enabled"),
                        messages_via_responses_enabled: row
                            .get::<bool, _>("messages_via_responses_enabled"),
                        created_at_ms: row.get::<i64, _>("created_at_ms"),
                        updated_at_ms: row.get::<i64, _>("updated_at_ms"),
                    })
                    .collect())
            }
        }
    }

    pub async fn list_all_provider_models(&self) -> Result<Vec<ProviderModel>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, provider_id, upstream_model, alias, enabled, available, responses_via_chat_enabled, messages_via_chat_enabled, messages_via_responses_enabled, created_at_ms, updated_at_ms
FROM provider_models
ORDER BY provider_id ASC, upstream_model ASC, id ASC
"#,
                )
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| ProviderModel {
                        id: row.get::<i64, _>("id"),
                        provider_id: row.get::<i64, _>("provider_id"),
                        upstream_model: row.get::<String, _>("upstream_model"),
                        alias: row.get::<Option<String>, _>("alias"),
                        enabled: row.get::<i64, _>("enabled") != 0,
                        available: row.get::<i64, _>("available") != 0,
                        responses_via_chat_enabled: row.get::<i64, _>("responses_via_chat_enabled")
                            != 0,
                        messages_via_chat_enabled: row.get::<i64, _>("messages_via_chat_enabled")
                            != 0,
                        messages_via_responses_enabled: row
                            .get::<i64, _>("messages_via_responses_enabled")
                            != 0,
                        created_at_ms: row.get::<i64, _>("created_at_ms"),
                        updated_at_ms: row.get::<i64, _>("updated_at_ms"),
                    })
                    .collect())
            }
            Database::Postgres(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, provider_id, upstream_model, alias, enabled, available, responses_via_chat_enabled, messages_via_chat_enabled, messages_via_responses_enabled, created_at_ms, updated_at_ms
FROM provider_models
ORDER BY provider_id ASC, upstream_model ASC, id ASC
"#,
                )
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| ProviderModel {
                        id: row.get::<i64, _>("id"),
                        provider_id: row.get::<i64, _>("provider_id"),
                        upstream_model: row.get::<String, _>("upstream_model"),
                        alias: row.get::<Option<String>, _>("alias"),
                        enabled: row.get::<bool, _>("enabled"),
                        available: row.get::<bool, _>("available"),
                        responses_via_chat_enabled: row
                            .get::<bool, _>("responses_via_chat_enabled"),
                        messages_via_chat_enabled: row.get::<bool, _>("messages_via_chat_enabled"),
                        messages_via_responses_enabled: row
                            .get::<bool, _>("messages_via_responses_enabled"),
                        created_at_ms: row.get::<i64, _>("created_at_ms"),
                        updated_at_ms: row.get::<i64, _>("updated_at_ms"),
                    })
                    .collect())
            }
        }
    }

    pub async fn upsert_provider_models(
        &self,
        provider_id: i64,
        upstream_models: &[String],
        now_ms: i64,
    ) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                let mut tx = pool.begin().await?;
                sqlx::query("UPDATE provider_models SET available = 0, updated_at_ms = ? WHERE provider_id = ?")
                    .bind(now_ms)
                    .bind(provider_id)
                    .execute(&mut *tx)
                    .await?;
                if !upstream_models.is_empty() {
                    let mut builder: QueryBuilder<Sqlite> = QueryBuilder::new(
                        "INSERT INTO provider_models (provider_id, upstream_model, alias, enabled, available, responses_via_chat_enabled, messages_via_chat_enabled, created_at_ms, updated_at_ms) ",
                    );
                    builder.push_values(upstream_models, |mut row, model| {
                        row.push_bind(provider_id);
                        row.push_bind(model);
                        row.push_bind(Option::<String>::None);
                        row.push_bind(1_i64);
                        row.push_bind(1_i64);
                        row.push_bind(0_i64);
                        row.push_bind(0_i64);
                        row.push_bind(now_ms);
                        row.push_bind(now_ms);
                    });
                    builder.push(
                        " ON CONFLICT(provider_id, upstream_model) DO UPDATE SET available = 1, updated_at_ms = excluded.updated_at_ms",
                    );
                    builder.build().persistent(false).execute(&mut *tx).await?;
                }
                sqlx::query(
                    "UPDATE provider_models SET available = 1, updated_at_ms = ? \
                     WHERE provider_id = ? AND upstream_model IN ( \
                       SELECT DISTINCT ukm.model_name \
                       FROM upstream_key_models ukm \
                       JOIN upstream_keys uk ON uk.id = ukm.upstream_key_id \
                       WHERE uk.provider_id = ? AND ukm.enabled = 1 \
                     )",
                )
                .bind(now_ms)
                .bind(provider_id)
                .bind(provider_id)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                Ok(())
            }
            Database::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                sqlx::query("UPDATE provider_models SET available = FALSE, updated_at_ms = $1 WHERE provider_id = $2")
                    .bind(now_ms)
                    .bind(provider_id)
                    .execute(&mut *tx)
                    .await?;
                if !upstream_models.is_empty() {
                    let mut builder: QueryBuilder<Postgres> = QueryBuilder::new(
                        "INSERT INTO provider_models (provider_id, upstream_model, alias, enabled, available, responses_via_chat_enabled, messages_via_chat_enabled, created_at_ms, updated_at_ms) ",
                    );
                    builder.push_values(upstream_models, |mut row, model| {
                        row.push_bind(provider_id);
                        row.push_bind(model);
                        row.push_bind(Option::<String>::None);
                        row.push_bind(true);
                        row.push_bind(true);
                        row.push_bind(false);
                        row.push_bind(false);
                        row.push_bind(now_ms);
                        row.push_bind(now_ms);
                    });
                    builder.push(
                        " ON CONFLICT (provider_id, upstream_model) DO UPDATE SET available = TRUE, updated_at_ms = excluded.updated_at_ms",
                    );
                    builder.build().persistent(false).execute(&mut *tx).await?;
                }
                sqlx::query(
                    "UPDATE provider_models SET available = TRUE, updated_at_ms = $1 \
                     WHERE provider_id = $2 AND upstream_model IN ( \
                       SELECT DISTINCT ukm.model_name \
                       FROM upstream_key_models ukm \
                       JOIN upstream_keys uk ON uk.id = ukm.upstream_key_id \
                       WHERE uk.provider_id = $3 AND ukm.enabled = TRUE \
                     )",
                )
                .bind(now_ms)
                .bind(provider_id)
                .bind(provider_id)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                Ok(())
            }
        }
    }

    pub async fn apply_selected_provider_models(
        &self,
        provider_id: i64,
        selected_models: &[String],
        remote_models: Option<&[String]>,
        now_ms: i64,
    ) -> Result<(), DbError> {
        let is_available = |model: &String| -> bool {
            remote_models
                .is_none_or(|remote| remote.binary_search(model).is_ok() || remote.contains(model))
        };
        match self {
            Database::Sqlite(pool) => {
                let mut tx = pool.begin().await?;
                if selected_models.is_empty() {
                    sqlx::query(
                        "DELETE FROM provider_models \
                         WHERE provider_id = ? \
                           AND upstream_model NOT IN ( \
                             SELECT DISTINCT ukm.model_name \
                             FROM upstream_key_models ukm \
                             JOIN upstream_keys uk ON uk.id = ukm.upstream_key_id \
                             WHERE uk.provider_id = ? AND ukm.enabled = 1 \
                           )",
                    )
                    .bind(provider_id)
                    .bind(provider_id)
                    .execute(&mut *tx)
                    .await?;
                } else {
                    let mut del_qb: QueryBuilder<Sqlite> =
                        QueryBuilder::new("DELETE FROM provider_models WHERE provider_id = ");
                    del_qb.push_bind(provider_id);
                    del_qb.push(" AND upstream_model NOT IN (");
                    {
                        let mut sep = del_qb.separated(", ");
                        for model in selected_models {
                            sep.push_bind(model);
                        }
                    }
                    del_qb.push(
                        ") AND upstream_model NOT IN ( \
                           SELECT DISTINCT ukm.model_name \
                           FROM upstream_key_models ukm \
                           JOIN upstream_keys uk ON uk.id = ukm.upstream_key_id \
                           WHERE uk.provider_id = ",
                    );
                    del_qb.push_bind(provider_id);
                    del_qb.push(" AND ukm.enabled = 1)");
                    del_qb.build().persistent(false).execute(&mut *tx).await?;

                    let mut builder: QueryBuilder<Sqlite> = QueryBuilder::new(
                        "INSERT INTO provider_models (provider_id, upstream_model, alias, enabled, available, responses_via_chat_enabled, messages_via_chat_enabled, created_at_ms, updated_at_ms) ",
                    );
                    builder.push_values(selected_models, |mut row, model| {
                        row.push_bind(provider_id);
                        row.push_bind(model);
                        row.push_bind(Option::<String>::None);
                        row.push_bind(1_i64);
                        row.push_bind(i64::from(is_available(model)));
                        row.push_bind(0_i64);
                        row.push_bind(0_i64);
                        row.push_bind(now_ms);
                        row.push_bind(now_ms);
                    });
                    builder.push(
                        " ON CONFLICT(provider_id, upstream_model) DO UPDATE SET available = excluded.available, updated_at_ms = excluded.updated_at_ms",
                    );
                    builder.build().persistent(false).execute(&mut *tx).await?;
                }
                sqlx::query(
                    "UPDATE provider_models SET available = 1, updated_at_ms = ? \
                     WHERE provider_id = ? AND upstream_model IN ( \
                       SELECT DISTINCT ukm.model_name \
                       FROM upstream_key_models ukm \
                       JOIN upstream_keys uk ON uk.id = ukm.upstream_key_id \
                       WHERE uk.provider_id = ? AND ukm.enabled = 1 \
                     )",
                )
                .bind(now_ms)
                .bind(provider_id)
                .bind(provider_id)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                bump_stats_generation();
                Ok(())
            }
            Database::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                if selected_models.is_empty() {
                    sqlx::query(
                        "DELETE FROM provider_models \
                         WHERE provider_id = $1 \
                           AND upstream_model NOT IN ( \
                             SELECT DISTINCT ukm.model_name \
                             FROM upstream_key_models ukm \
                             JOIN upstream_keys uk ON uk.id = ukm.upstream_key_id \
                             WHERE uk.provider_id = $2 AND ukm.enabled = TRUE \
                           )",
                    )
                    .bind(provider_id)
                    .bind(provider_id)
                    .execute(&mut *tx)
                    .await?;
                } else {
                    let mut del_qb: QueryBuilder<Postgres> =
                        QueryBuilder::new("DELETE FROM provider_models WHERE provider_id = ");
                    del_qb.push_bind(provider_id);
                    del_qb.push(" AND upstream_model NOT IN (");
                    {
                        let mut sep = del_qb.separated(", ");
                        for model in selected_models {
                            sep.push_bind(model);
                        }
                    }
                    del_qb.push(
                        ") AND upstream_model NOT IN ( \
                           SELECT DISTINCT ukm.model_name \
                           FROM upstream_key_models ukm \
                           JOIN upstream_keys uk ON uk.id = ukm.upstream_key_id \
                           WHERE uk.provider_id = ",
                    );
                    del_qb.push_bind(provider_id);
                    del_qb.push(" AND ukm.enabled = TRUE)");
                    del_qb.build().persistent(false).execute(&mut *tx).await?;

                    let mut builder: QueryBuilder<Postgres> = QueryBuilder::new(
                        "INSERT INTO provider_models (provider_id, upstream_model, alias, enabled, available, responses_via_chat_enabled, messages_via_chat_enabled, created_at_ms, updated_at_ms) ",
                    );
                    builder.push_values(selected_models, |mut row, model| {
                        row.push_bind(provider_id);
                        row.push_bind(model);
                        row.push_bind(Option::<String>::None);
                        row.push_bind(true);
                        row.push_bind(is_available(model));
                        row.push_bind(false);
                        row.push_bind(false);
                        row.push_bind(now_ms);
                        row.push_bind(now_ms);
                    });
                    builder.push(
                        " ON CONFLICT (provider_id, upstream_model) DO UPDATE SET available = EXCLUDED.available, updated_at_ms = EXCLUDED.updated_at_ms",
                    );
                    builder.build().persistent(false).execute(&mut *tx).await?;
                }
                sqlx::query(
                    "UPDATE provider_models SET available = TRUE, updated_at_ms = $1 \
                     WHERE provider_id = $2 AND upstream_model IN ( \
                       SELECT DISTINCT ukm.model_name \
                       FROM upstream_key_models ukm \
                       JOIN upstream_keys uk ON uk.id = ukm.upstream_key_id \
                       WHERE uk.provider_id = $3 AND ukm.enabled = TRUE \
                     )",
                )
                .bind(now_ms)
                .bind(provider_id)
                .bind(provider_id)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                bump_stats_generation();
                Ok(())
            }
        }
    }

    pub async fn add_provider_models(
        &self,
        provider_id: i64,
        upstream_models: &[String],
        now_ms: i64,
    ) -> Result<(), DbError> {
        if upstream_models.is_empty() {
            return Ok(());
        }
        match self {
            Database::Sqlite(pool) => {
                let mut builder: QueryBuilder<Sqlite> = QueryBuilder::new(
                    "INSERT INTO provider_models (provider_id, upstream_model, alias, enabled, available, responses_via_chat_enabled, messages_via_chat_enabled, created_at_ms, updated_at_ms) ",
                );
                builder.push_values(upstream_models, |mut row, model| {
                    row.push_bind(provider_id);
                    row.push_bind(model);
                    row.push_bind(Option::<String>::None);
                    row.push_bind(1_i64);
                    row.push_bind(1_i64);
                    row.push_bind(0_i64);
                    row.push_bind(0_i64);
                    row.push_bind(now_ms);
                    row.push_bind(now_ms);
                });
                builder.push(
                    " ON CONFLICT(provider_id, upstream_model) DO UPDATE SET available = 1, updated_at_ms = excluded.updated_at_ms",
                );
                builder.build().persistent(false).execute(pool).await?;
                Ok(())
            }
            Database::Postgres(pool) => {
                let mut builder: QueryBuilder<Postgres> = QueryBuilder::new(
                    "INSERT INTO provider_models (provider_id, upstream_model, alias, enabled, available, responses_via_chat_enabled, messages_via_chat_enabled, created_at_ms, updated_at_ms) ",
                );
                builder.push_values(upstream_models, |mut row, model| {
                    row.push_bind(provider_id);
                    row.push_bind(model);
                    row.push_bind(Option::<String>::None);
                    row.push_bind(true);
                    row.push_bind(true);
                    row.push_bind(false);
                    row.push_bind(false);
                    row.push_bind(now_ms);
                    row.push_bind(now_ms);
                });
                builder.push(
                    " ON CONFLICT (provider_id, upstream_model) DO UPDATE SET available = TRUE, updated_at_ms = excluded.updated_at_ms",
                );
                builder.build().persistent(false).execute(pool).await?;
                Ok(())
            }
        }
    }

    pub async fn upstream_key_provider_id(
        &self,
        upstream_key_id: i64,
    ) -> Result<Option<i64>, DbError> {
        match self {
            Database::Sqlite(pool) => Ok(sqlx::query_scalar(
                "SELECT provider_id FROM upstream_keys WHERE id = ?",
            )
            .bind(upstream_key_id)
            .fetch_optional(pool)
            .await?),
            Database::Postgres(pool) => Ok(sqlx::query_scalar(
                "SELECT provider_id FROM upstream_keys WHERE id = $1",
            )
            .bind(upstream_key_id)
            .fetch_optional(pool)
            .await?),
        }
    }

    pub(crate) async fn update_provider_model(
        &self,
        id: i64,
        patch: ProviderModelPatch,
        now_ms: i64,
    ) -> Result<(), DbError> {
        let ProviderModelPatch {
            alias,
            enabled,
            responses_via_chat_enabled,
            messages_via_chat_enabled,
            messages_via_responses_enabled,
        } = patch;
        if alias.is_none()
            && enabled.is_none()
            && responses_via_chat_enabled.is_none()
            && messages_via_chat_enabled.is_none()
            && messages_via_responses_enabled.is_none()
        {
            return Ok(());
        }
        let update_alias = alias.is_some();
        let alias = alias.flatten().and_then(|raw| {
            let trimmed = raw.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });
        match self {
            Database::Sqlite(pool) => {
                sqlx::query(
                    r#"UPDATE provider_models SET
                        alias = CASE WHEN ? THEN ? ELSE alias END,
                        enabled = COALESCE(?, enabled),
                        responses_via_chat_enabled = COALESCE(?, responses_via_chat_enabled),
                        messages_via_chat_enabled = COALESCE(?, messages_via_chat_enabled),
                        messages_via_responses_enabled = COALESCE(?, messages_via_responses_enabled),
                        updated_at_ms = ?
                        WHERE id = ?"#,
                )
                .bind(update_alias)
                .bind(alias)
                .bind(enabled)
                .bind(responses_via_chat_enabled)
                .bind(messages_via_chat_enabled)
                .bind(messages_via_responses_enabled)
                .bind(now_ms)
                .bind(id)
                .execute(pool)
                .await?;
            }
            Database::Postgres(pool) => {
                sqlx::query(
                    r#"UPDATE provider_models SET
                        alias = CASE WHEN $1 THEN $2 ELSE alias END,
                        enabled = COALESCE($3, enabled),
                        responses_via_chat_enabled = COALESCE($4, responses_via_chat_enabled),
                        messages_via_chat_enabled = COALESCE($5, messages_via_chat_enabled),
                        messages_via_responses_enabled = COALESCE($6, messages_via_responses_enabled),
                        updated_at_ms = $7
                        WHERE id = $8"#,
                )
                .bind(update_alias)
                .bind(alias)
                .bind(enabled)
                .bind(responses_via_chat_enabled)
                .bind(messages_via_chat_enabled)
                .bind(messages_via_responses_enabled)
                .bind(now_ms)
                .bind(id)
                .execute(pool)
                .await?;
            }
        }
        Ok(())
    }

    pub async fn delete_provider_model(&self, id: i64) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                sqlx::query("DELETE FROM provider_models WHERE id = ?")
                    .bind(id)
                    .execute(pool)
                    .await?;
                Ok(())
            }
            Database::Postgres(pool) => {
                sqlx::query("DELETE FROM provider_models WHERE id = $1")
                    .bind(id)
                    .execute(pool)
                    .await?;
                Ok(())
            }
        }
    }

    pub async fn list_upstream_key_models_by_key(
        &self,
        upstream_key_id: i64,
    ) -> Result<Vec<UpstreamKeyModel>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, upstream_key_id, model_name, enabled, created_at_ms, updated_at_ms
FROM upstream_key_models
WHERE upstream_key_id = ?
ORDER BY model_name ASC, id ASC
"#,
                )
                .bind(upstream_key_id)
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| UpstreamKeyModel {
                        id: row.get::<i64, _>("id"),
                        upstream_key_id: row.get::<i64, _>("upstream_key_id"),
                        model_name: row.get::<String, _>("model_name"),
                        enabled: row.get::<i64, _>("enabled") != 0,
                        created_at_ms: row.get::<i64, _>("created_at_ms"),
                        updated_at_ms: row.get::<i64, _>("updated_at_ms"),
                    })
                    .collect())
            }
            Database::Postgres(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, upstream_key_id, model_name, enabled, created_at_ms, updated_at_ms
FROM upstream_key_models
WHERE upstream_key_id = $1
ORDER BY model_name ASC, id ASC
"#,
                )
                .bind(upstream_key_id)
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| UpstreamKeyModel {
                        id: row.get::<i64, _>("id"),
                        upstream_key_id: row.get::<i64, _>("upstream_key_id"),
                        model_name: row.get::<String, _>("model_name"),
                        enabled: row.get::<bool, _>("enabled"),
                        created_at_ms: row.get::<i64, _>("created_at_ms"),
                        updated_at_ms: row.get::<i64, _>("updated_at_ms"),
                    })
                    .collect())
            }
        }
    }

    pub async fn list_all_upstream_key_models(&self) -> Result<Vec<UpstreamKeyModel>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, upstream_key_id, model_name, enabled, created_at_ms, updated_at_ms
FROM upstream_key_models
ORDER BY upstream_key_id ASC, model_name ASC, id ASC
"#,
                )
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| UpstreamKeyModel {
                        id: row.get::<i64, _>("id"),
                        upstream_key_id: row.get::<i64, _>("upstream_key_id"),
                        model_name: row.get::<String, _>("model_name"),
                        enabled: row.get::<i64, _>("enabled") != 0,
                        created_at_ms: row.get::<i64, _>("created_at_ms"),
                        updated_at_ms: row.get::<i64, _>("updated_at_ms"),
                    })
                    .collect())
            }
            Database::Postgres(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT id, upstream_key_id, model_name, enabled, created_at_ms, updated_at_ms
FROM upstream_key_models
ORDER BY upstream_key_id ASC, model_name ASC, id ASC
"#,
                )
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| UpstreamKeyModel {
                        id: row.get::<i64, _>("id"),
                        upstream_key_id: row.get::<i64, _>("upstream_key_id"),
                        model_name: row.get::<String, _>("model_name"),
                        enabled: row.get::<bool, _>("enabled"),
                        created_at_ms: row.get::<i64, _>("created_at_ms"),
                        updated_at_ms: row.get::<i64, _>("updated_at_ms"),
                    })
                    .collect())
            }
        }
    }

    pub async fn upsert_upstream_key_models(
        &self,
        upstream_key_id: i64,
        model_names: &[String],
        now_ms: i64,
    ) -> Result<(), DbError> {
        if model_names.is_empty() {
            return Ok(());
        }

        match self {
            Database::Sqlite(pool) => {
                let mut builder: QueryBuilder<Sqlite> = QueryBuilder::new(
                    "INSERT INTO upstream_key_models (upstream_key_id, model_name, enabled, created_at_ms, updated_at_ms) ",
                );
                builder.push_values(model_names, |mut row, model_name| {
                    row.push_bind(upstream_key_id);
                    row.push_bind(model_name);
                    row.push_bind(1_i64);
                    row.push_bind(now_ms);
                    row.push_bind(now_ms);
                });
                builder.push(
                    " ON CONFLICT(upstream_key_id, model_name) DO UPDATE SET updated_at_ms = excluded.updated_at_ms",
                );
                builder.build().persistent(false).execute(pool).await?;
                Ok(())
            }
            Database::Postgres(pool) => {
                let mut builder: QueryBuilder<Postgres> = QueryBuilder::new(
                    "INSERT INTO upstream_key_models (upstream_key_id, model_name, enabled, created_at_ms, updated_at_ms) ",
                );
                builder.push_values(model_names, |mut row, model_name| {
                    row.push_bind(upstream_key_id);
                    row.push_bind(model_name);
                    row.push_bind(true);
                    row.push_bind(now_ms);
                    row.push_bind(now_ms);
                });
                builder.push(
                    " ON CONFLICT (upstream_key_id, model_name) DO UPDATE SET updated_at_ms = excluded.updated_at_ms",
                );
                builder.build().persistent(false).execute(pool).await?;
                Ok(())
            }
        }
    }

    pub async fn update_upstream_key_model(
        &self,
        id: i64,
        enabled: bool,
        now_ms: i64,
    ) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                sqlx::query(
                    r#"
UPDATE upstream_key_models
SET enabled = ?, updated_at_ms = ?
WHERE id = ?
"#,
                )
                .bind(if enabled { 1_i64 } else { 0_i64 })
                .bind(now_ms)
                .bind(id)
                .execute(pool)
                .await?;
                Ok(())
            }
            Database::Postgres(pool) => {
                sqlx::query(
                    r#"
UPDATE upstream_key_models
SET enabled = $1, updated_at_ms = $2
WHERE id = $3
"#,
                )
                .bind(enabled)
                .bind(now_ms)
                .bind(id)
                .execute(pool)
                .await?;
                Ok(())
            }
        }
    }

    pub async fn delete_upstream_key_model(&self, id: i64) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                sqlx::query("DELETE FROM upstream_key_models WHERE id = ?")
                    .bind(id)
                    .execute(pool)
                    .await?;
                Ok(())
            }
            Database::Postgres(pool) => {
                sqlx::query("DELETE FROM upstream_key_models WHERE id = $1")
                    .bind(id)
                    .execute(pool)
                    .await?;
                Ok(())
            }
        }
    }

    pub async fn list_gateway_model_policies(&self) -> Result<Vec<GatewayModelPolicy>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT model_name, enabled, created_at_ms, updated_at_ms
FROM gateway_model_policies
ORDER BY model_name ASC
"#,
                )
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| GatewayModelPolicy {
                        model_name: row.get::<String, _>("model_name"),
                        enabled: row.get::<i64, _>("enabled") != 0,
                        created_at_ms: row.get::<i64, _>("created_at_ms"),
                        updated_at_ms: row.get::<i64, _>("updated_at_ms"),
                    })
                    .collect())
            }
            Database::Postgres(pool) => {
                let rows = sqlx::query(
                    r#"
SELECT model_name, enabled, created_at_ms, updated_at_ms
FROM gateway_model_policies
ORDER BY model_name ASC
"#,
                )
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|row| GatewayModelPolicy {
                        model_name: row.get::<String, _>("model_name"),
                        enabled: row.get::<bool, _>("enabled"),
                        created_at_ms: row.get::<i64, _>("created_at_ms"),
                        updated_at_ms: row.get::<i64, _>("updated_at_ms"),
                    })
                    .collect())
            }
        }
    }

    pub async fn upsert_gateway_model_policy(
        &self,
        model_name: &str,
        enabled: bool,
        now_ms: i64,
    ) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                sqlx::query(
                    r#"
INSERT INTO gateway_model_policies (model_name, enabled, created_at_ms, updated_at_ms)
VALUES (?, ?, ?, ?)
ON CONFLICT(model_name) DO UPDATE SET enabled = excluded.enabled, updated_at_ms = excluded.updated_at_ms
"#,
                )
                .bind(model_name)
                .bind(if enabled { 1_i64 } else { 0_i64 })
                .bind(now_ms)
                .bind(now_ms)
                .execute(pool)
                .await?;
                Ok(())
            }
            Database::Postgres(pool) => {
                sqlx::query(
                    r#"
INSERT INTO gateway_model_policies (model_name, enabled, created_at_ms, updated_at_ms)
VALUES ($1, $2, $3, $4)
ON CONFLICT (model_name) DO UPDATE SET enabled = excluded.enabled, updated_at_ms = excluded.updated_at_ms
"#,
                )
                .bind(model_name)
                .bind(enabled)
                .bind(now_ms)
                .bind(now_ms)
                .execute(pool)
                .await?;
                Ok(())
            }
        }
    }

    pub async fn list_latest_model_prices(&self) -> Result<Vec<ModelPrice>, DbError> {
        match self {
            Database::Sqlite(pool) => list_latest_model_prices_sqlite(pool).await,
            Database::Postgres(pool) => list_latest_model_prices_postgres(pool).await,
        }
    }

    pub async fn active_model_prices_fingerprint(&self) -> Result<(i64, i64, i64), DbError> {
        match self {
            Database::Sqlite(pool) => {
                let row = sqlx::query(
                    "SELECT COUNT(*) AS cnt, COALESCE(MAX(updated_at_ms), 0) AS max_upd, COALESCE(MAX(id), 0) AS max_id FROM model_prices WHERE active != 0",
                )
                .fetch_one(pool)
                .await?;
                Ok((
                    row.get::<i64, _>("cnt"),
                    row.get::<i64, _>("max_upd"),
                    row.get::<i64, _>("max_id"),
                ))
            }
            Database::Postgres(pool) => {
                let row = sqlx::query(
                    "SELECT COUNT(*)::BIGINT AS cnt, COALESCE(MAX(updated_at_ms), 0)::BIGINT AS max_upd, COALESCE(MAX(id), 0)::BIGINT AS max_id FROM model_prices WHERE active",
                )
                .fetch_one(pool)
                .await?;
                Ok((
                    row.get::<i64, _>("cnt"),
                    row.get::<i64, _>("max_upd"),
                    row.get::<i64, _>("max_id"),
                ))
            }
        }
    }

    pub async fn list_model_aliases(&self) -> Result<Vec<ModelAlias>, DbError> {
        match self {
            Database::Sqlite(pool) => list_model_aliases_sqlite(pool).await,
            Database::Postgres(pool) => list_model_aliases_postgres(pool).await,
        }
    }

    pub async fn insert_model_alias(
        &self,
        name: &str,
        enabled: bool,
        mode: &str,
        now_ms: i64,
    ) -> Result<i64, DbError> {
        match self {
            Database::Sqlite(pool) => {
                let res = sqlx::query(
                    r#"
INSERT INTO model_aliases (name, enabled, mode, created_at_ms, updated_at_ms)
VALUES (?, ?, ?, ?, ?)
"#,
                )
                .bind(name)
                .bind(if enabled { 1_i64 } else { 0_i64 })
                .bind(mode)
                .bind(now_ms)
                .bind(now_ms)
                .execute(pool)
                .await?;
                Ok(res.last_insert_rowid())
            }
            Database::Postgres(pool) => {
                let row = sqlx::query(
                    r#"
INSERT INTO model_aliases (name, enabled, mode, created_at_ms, updated_at_ms)
VALUES ($1, $2, $3, $4, $5)
RETURNING id
"#,
                )
                .bind(name)
                .bind(enabled)
                .bind(mode)
                .bind(now_ms)
                .bind(now_ms)
                .fetch_one(pool)
                .await?;
                Ok(row.get::<i64, _>("id"))
            }
        }
    }

    pub async fn update_model_alias(
        &self,
        id: i64,
        name: &str,
        enabled: bool,
        mode: &str,
        now_ms: i64,
    ) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                sqlx::query(
                    r#"
UPDATE model_aliases
SET name = ?, enabled = ?, mode = ?, updated_at_ms = ?
WHERE id = ?
"#,
                )
                .bind(name)
                .bind(if enabled { 1_i64 } else { 0_i64 })
                .bind(mode)
                .bind(now_ms)
                .bind(id)
                .execute(pool)
                .await?;
            }
            Database::Postgres(pool) => {
                sqlx::query(
                    r#"
UPDATE model_aliases
SET name = $1, enabled = $2, mode = $3, updated_at_ms = $4
WHERE id = $5
"#,
                )
                .bind(name)
                .bind(enabled)
                .bind(mode)
                .bind(now_ms)
                .bind(id)
                .execute(pool)
                .await?;
            }
        }
        Ok(())
    }

    pub async fn delete_model_alias(&self, id: i64) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                sqlx::query("DELETE FROM model_aliases WHERE id = ?")
                    .bind(id)
                    .execute(pool)
                    .await?;
            }
            Database::Postgres(pool) => {
                sqlx::query("DELETE FROM model_aliases WHERE id = $1")
                    .bind(id)
                    .execute(pool)
                    .await?;
            }
        }
        Ok(())
    }

    pub async fn list_model_alias_targets(
        &self,
        alias_id: Option<i64>,
    ) -> Result<Vec<ModelAliasTarget>, DbError> {
        match self {
            Database::Sqlite(pool) => list_model_alias_targets_sqlite(pool, alias_id).await,
            Database::Postgres(pool) => list_model_alias_targets_postgres(pool, alias_id).await,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "insert path mirrors model_alias_targets table columns"
    )]
    pub async fn insert_model_alias_target(
        &self,
        alias_id: i64,
        provider_id: i64,
        upstream_model: &str,
        enabled: bool,
        priority: i32,
        weight: i32,
        now_ms: i64,
    ) -> Result<i64, DbError> {
        match self {
            Database::Sqlite(pool) => {
                let res = sqlx::query(
                    r#"
INSERT INTO model_alias_targets (alias_id, provider_id, upstream_model, enabled, priority, weight, created_at_ms, updated_at_ms)
VALUES (?, ?, ?, ?, ?, ?, ?, ?)
"#,
                )
                .bind(alias_id)
                .bind(provider_id)
                .bind(upstream_model)
                .bind(if enabled { 1_i64 } else { 0_i64 })
                .bind(priority as i64)
                .bind(weight as i64)
                .bind(now_ms)
                .bind(now_ms)
                .execute(pool)
                .await?;
                Ok(res.last_insert_rowid())
            }
            Database::Postgres(pool) => {
                let row = sqlx::query(
                    r#"
INSERT INTO model_alias_targets (alias_id, provider_id, upstream_model, enabled, priority, weight, created_at_ms, updated_at_ms)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
RETURNING id
"#,
                )
                .bind(alias_id)
                .bind(provider_id)
                .bind(upstream_model)
                .bind(enabled)
                .bind(priority)
                .bind(weight)
                .bind(now_ms)
                .bind(now_ms)
                .fetch_one(pool)
                .await?;
                Ok(row.get::<i64, _>("id"))
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "update path mirrors model_alias_targets table columns"
    )]
    pub async fn update_model_alias_target(
        &self,
        id: i64,
        provider_id: i64,
        upstream_model: &str,
        enabled: bool,
        priority: i32,
        weight: i32,
        now_ms: i64,
    ) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                sqlx::query(
                    r#"
UPDATE model_alias_targets
SET provider_id = ?, upstream_model = ?, enabled = ?, priority = ?, weight = ?, updated_at_ms = ?
WHERE id = ?
"#,
                )
                .bind(provider_id)
                .bind(upstream_model)
                .bind(if enabled { 1_i64 } else { 0_i64 })
                .bind(priority as i64)
                .bind(weight as i64)
                .bind(now_ms)
                .bind(id)
                .execute(pool)
                .await?;
            }
            Database::Postgres(pool) => {
                sqlx::query(
                    r#"
UPDATE model_alias_targets
SET provider_id = $1, upstream_model = $2, enabled = $3, priority = $4, weight = $5, updated_at_ms = $6
WHERE id = $7
"#,
                )
                .bind(provider_id)
                .bind(upstream_model)
                .bind(enabled)
                .bind(priority)
                .bind(weight)
                .bind(now_ms)
                .bind(id)
                .execute(pool)
                .await?;
            }
        }
        Ok(())
    }

    pub async fn delete_model_alias_target(&self, id: i64) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                sqlx::query("DELETE FROM model_alias_targets WHERE id = ?")
                    .bind(id)
                    .execute(pool)
                    .await?;
            }
            Database::Postgres(pool) => {
                sqlx::query("DELETE FROM model_alias_targets WHERE id = $1")
                    .bind(id)
                    .execute(pool)
                    .await?;
            }
        }
        Ok(())
    }

    pub async fn upsert_stats_hourly(&self, rows: &[StatsHourlyRow]) -> Result<(), DbError> {
        let res = match self {
            Database::Sqlite(pool) => upsert_stats_hourly_sqlite(pool, rows).await,
            Database::Postgres(pool) => upsert_stats_hourly_postgres(pool, rows).await,
        };
        if res.is_ok() && !rows.is_empty() {
            bump_stats_generation();
        }
        res
    }

    pub async fn list_runtime_settings(&self) -> Result<Vec<RuntimeSettingRow>, DbError> {
        match self {
            Database::Sqlite(pool) => list_runtime_settings_sqlite(pool).await,
            Database::Postgres(pool) => list_runtime_settings_postgres(pool).await,
        }
    }

    pub async fn upsert_runtime_setting(
        &self,
        key: &str,
        value_json: &str,
        now_ms: i64,
    ) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                sqlx::query(
                    r#"
INSERT INTO runtime_settings (key, value_json, updated_at_ms)
VALUES (?, ?, ?)
ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms
"#,
                )
                .bind(key)
                .bind(value_json)
                .bind(now_ms)
                .execute(pool)
                .await?;
            }
            Database::Postgres(pool) => {
                sqlx::query(
                    r#"
INSERT INTO runtime_settings (key, value_json, updated_at_ms)
VALUES ($1, $2, $3)
ON CONFLICT(key) DO UPDATE SET value_json = EXCLUDED.value_json, updated_at_ms = EXCLUDED.updated_at_ms
"#,
                )
                .bind(key)
                .bind(value_json)
                .bind(now_ms)
                .execute(pool)
                .await?;
            }
        }
        Ok(())
    }

    pub async fn get_console_preference(&self, key: &str) -> Result<Option<String>, DbError> {
        match self {
            Database::Sqlite(pool) => {
                let row = sqlx::query("SELECT value_json FROM console_preferences WHERE key = ?")
                    .bind(key)
                    .fetch_optional(pool)
                    .await?;
                Ok(row.map(|row| row.get::<String, _>("value_json")))
            }
            Database::Postgres(pool) => {
                let row = sqlx::query("SELECT value_json FROM console_preferences WHERE key = $1")
                    .bind(key)
                    .fetch_optional(pool)
                    .await?;
                Ok(row.map(|row| row.get::<String, _>("value_json")))
            }
        }
    }

    pub async fn upsert_console_preference(
        &self,
        key: &str,
        value_json: &str,
        now_ms: i64,
    ) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                sqlx::query(
                    r#"
INSERT INTO console_preferences (key, value_json, updated_at_ms)
VALUES (?, ?, ?)
ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms
"#,
                )
                .bind(key)
                .bind(value_json)
                .bind(now_ms)
                .execute(pool)
                .await?;
            }
            Database::Postgres(pool) => {
                sqlx::query(
                    r#"
INSERT INTO console_preferences (key, value_json, updated_at_ms)
VALUES ($1, $2, $3)
ON CONFLICT(key) DO UPDATE SET value_json = EXCLUDED.value_json, updated_at_ms = EXCLUDED.updated_at_ms
"#,
                )
                .bind(key)
                .bind(value_json)
                .bind(now_ms)
                .execute(pool)
                .await?;
            }
        }
        Ok(())
    }
}

async fn upsert_model_route_sqlite(
    pool: &SqlitePool,
    model_name: &str,
    enabled: bool,
    provider_ids: &[i64],
    now_ms: i64,
) -> Result<(), DbError> {
    // Acquire the write lock before reading to avoid SQLITE_BUSY_SNAPSHOT during telemetry flushes.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;

    let existing = sqlx::query(
        r#"
SELECT id
FROM model_routes
WHERE model_name = ?
LIMIT 1
"#,
    )
    .bind(model_name)
    .fetch_optional(&mut *tx)
    .await?;

    let route_id = if let Some(row) = existing {
        let id = row.get::<i64, _>("id");
        sqlx::query(
            r#"
UPDATE model_routes
SET enabled = ?, updated_at_ms = ?
WHERE id = ?
"#,
        )
        .bind(if enabled { 1_i64 } else { 0_i64 })
        .bind(now_ms)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM model_route_providers WHERE route_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        id
    } else {
        let res = sqlx::query(
            r#"
INSERT INTO model_routes (model_name, enabled, created_at_ms, updated_at_ms)
VALUES (?, ?, ?, ?)
"#,
        )
        .bind(model_name)
        .bind(if enabled { 1_i64 } else { 0_i64 })
        .bind(now_ms)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
        res.last_insert_rowid()
    };

    for pid in provider_ids {
        sqlx::query(
            r#"
INSERT INTO model_route_providers (route_id, provider_id)
VALUES (?, ?)
ON CONFLICT(route_id, provider_id) DO NOTHING
"#,
        )
        .bind(route_id)
        .bind(*pid)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(())
}

async fn upsert_model_route_postgres(
    pool: &PgPool,
    model_name: &str,
    enabled: bool,
    provider_ids: &[i64],
    now_ms: i64,
) -> Result<(), DbError> {
    let mut tx = pool.begin().await?;

    let existing = sqlx::query(
        r#"
SELECT id
FROM model_routes
WHERE model_name = $1
LIMIT 1
"#,
    )
    .bind(model_name)
    .fetch_optional(&mut *tx)
    .await?;

    let route_id = if let Some(row) = existing {
        let id = row.get::<i64, _>("id");
        sqlx::query(
            r#"
UPDATE model_routes
SET enabled = $1, updated_at_ms = $2
WHERE id = $3
"#,
        )
        .bind(enabled)
        .bind(now_ms)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM model_route_providers WHERE route_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        id
    } else {
        let row = sqlx::query(
            r#"
INSERT INTO model_routes (model_name, enabled, created_at_ms, updated_at_ms)
VALUES ($1, $2, $3, $4)
RETURNING id
"#,
        )
        .bind(model_name)
        .bind(enabled)
        .bind(now_ms)
        .bind(now_ms)
        .fetch_one(&mut *tx)
        .await?;
        row.get::<i64, _>("id")
    };

    for pid in provider_ids {
        sqlx::query(
            r#"
INSERT INTO model_route_providers (route_id, provider_id)
VALUES ($1, $2)
ON CONFLICT(route_id, provider_id) DO NOTHING
"#,
        )
        .bind(route_id)
        .bind(*pid)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(())
}

async fn list_stats_daily_by_date_sqlite(
    pool: &SqlitePool,
    date: &str,
) -> Result<Vec<StatsDailyRow>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT date, api_key_id, request_success, request_failed,
       input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
       reasoning_output_tokens, usage_observed_requests,
       wait_time_ms, updated_at_ms
FROM stats_daily
WHERE date = ?
ORDER BY api_key_id ASC
"#,
    )
    .bind(date)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(row_to_stats_daily_sqlite).collect())
}

async fn list_stats_daily_by_date_postgres(
    pool: &PgPool,
    date: &str,
) -> Result<Vec<StatsDailyRow>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT date, api_key_id, request_success, request_failed,
       input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
       reasoning_output_tokens, usage_observed_requests,
       wait_time_ms, updated_at_ms
FROM stats_daily
WHERE date = $1
ORDER BY api_key_id ASC
"#,
    )
    .bind(date)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(row_to_stats_daily_postgres).collect())
}

fn row_to_stats_daily_sqlite(row: sqlx::sqlite::SqliteRow) -> StatsDailyRow {
    StatsDailyRow {
        date: row.get::<String, _>("date"),
        api_key_id: row.get::<i64, _>("api_key_id"),
        request_success: row.get::<i64, _>("request_success"),
        request_failed: row.get::<i64, _>("request_failed"),
        input_tokens: row.get::<i64, _>("input_tokens"),
        output_tokens: row.get::<i64, _>("output_tokens"),
        cache_read_input_tokens: row.get::<i64, _>("cache_read_input_tokens"),
        cache_creation_input_tokens: row.get::<i64, _>("cache_creation_input_tokens"),
        reasoning_output_tokens: row.get::<i64, _>("reasoning_output_tokens"),
        usage_observed_requests: row.get::<i64, _>("usage_observed_requests"),
        wait_time_ms: row.get::<i64, _>("wait_time_ms"),
        updated_at_ms: row.get::<i64, _>("updated_at_ms"),
    }
}

fn row_to_stats_daily_postgres(row: sqlx::postgres::PgRow) -> StatsDailyRow {
    StatsDailyRow {
        date: row.get::<String, _>("date"),
        api_key_id: row.get::<i64, _>("api_key_id"),
        request_success: row.get::<i64, _>("request_success"),
        request_failed: row.get::<i64, _>("request_failed"),
        input_tokens: row.get::<i64, _>("input_tokens"),
        output_tokens: row.get::<i64, _>("output_tokens"),
        cache_read_input_tokens: row.get::<i64, _>("cache_read_input_tokens"),
        cache_creation_input_tokens: row.get::<i64, _>("cache_creation_input_tokens"),
        reasoning_output_tokens: row.get::<i64, _>("reasoning_output_tokens"),
        usage_observed_requests: row.get::<i64, _>("usage_observed_requests"),
        wait_time_ms: row.get::<i64, _>("wait_time_ms"),
        updated_at_ms: row.get::<i64, _>("updated_at_ms"),
    }
}

async fn upsert_stats_daily_sqlite(
    pool: &SqlitePool,
    rows: &[StatsDailyRow],
) -> Result<(), DbError> {
    let mut tx = pool.begin().await?;
    for r in rows {
        sqlx::query(
            r#"
INSERT INTO stats_daily (
  date, api_key_id,
  request_success, request_failed,
  input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
  reasoning_output_tokens, usage_observed_requests,
  wait_time_ms, updated_at_ms
) VALUES (
  ?, ?,
  ?, ?,
  ?, ?, ?, ?,
  ?, ?,
  ?, ?
)
ON CONFLICT(date, api_key_id) DO UPDATE SET
  request_success = excluded.request_success,
  request_failed = excluded.request_failed,
  input_tokens = excluded.input_tokens,
  output_tokens = excluded.output_tokens,
  cache_read_input_tokens = excluded.cache_read_input_tokens,
  cache_creation_input_tokens = excluded.cache_creation_input_tokens,
  reasoning_output_tokens = excluded.reasoning_output_tokens,
  usage_observed_requests = excluded.usage_observed_requests,
  wait_time_ms = excluded.wait_time_ms,
  updated_at_ms = excluded.updated_at_ms
"#,
        )
        .bind(&r.date)
        .bind(r.api_key_id)
        .bind(r.request_success)
        .bind(r.request_failed)
        .bind(r.input_tokens)
        .bind(r.output_tokens)
        .bind(r.cache_read_input_tokens)
        .bind(r.cache_creation_input_tokens)
        .bind(r.reasoning_output_tokens)
        .bind(r.usage_observed_requests)
        .bind(r.wait_time_ms)
        .bind(r.updated_at_ms)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn upsert_stats_daily_postgres(pool: &PgPool, rows: &[StatsDailyRow]) -> Result<(), DbError> {
    let mut tx = pool.begin().await?;
    for r in rows {
        sqlx::query(
            r#"
INSERT INTO stats_daily (
  date, api_key_id,
  request_success, request_failed,
  input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
  reasoning_output_tokens, usage_observed_requests,
  wait_time_ms, updated_at_ms
) VALUES (
  $1, $2,
  $3, $4,
  $5, $6, $7, $8,
  $9, $10,
  $11, $12
)
ON CONFLICT(date, api_key_id) DO UPDATE SET
  request_success = EXCLUDED.request_success,
  request_failed = EXCLUDED.request_failed,
  input_tokens = EXCLUDED.input_tokens,
  output_tokens = EXCLUDED.output_tokens,
  cache_read_input_tokens = EXCLUDED.cache_read_input_tokens,
  cache_creation_input_tokens = EXCLUDED.cache_creation_input_tokens,
  reasoning_output_tokens = EXCLUDED.reasoning_output_tokens,
  usage_observed_requests = EXCLUDED.usage_observed_requests,
  wait_time_ms = EXCLUDED.wait_time_ms,
  updated_at_ms = EXCLUDED.updated_at_ms
"#,
        )
        .bind(&r.date)
        .bind(r.api_key_id)
        .bind(r.request_success)
        .bind(r.request_failed)
        .bind(r.input_tokens)
        .bind(r.output_tokens)
        .bind(r.cache_read_input_tokens)
        .bind(r.cache_creation_input_tokens)
        .bind(r.reasoning_output_tokens)
        .bind(r.usage_observed_requests)
        .bind(r.wait_time_ms)
        .bind(r.updated_at_ms)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn list_stats_daily_range_sqlite(
    pool: &SqlitePool,
    api_key_id: i64,
    start_date: &str,
    end_date: &str,
) -> Result<Vec<StatsDailyRow>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT date, api_key_id, request_success, request_failed,
       input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
       reasoning_output_tokens, usage_observed_requests,
       wait_time_ms, updated_at_ms
FROM stats_daily
WHERE api_key_id = ?
  AND date >= ?
  AND date <= ?
ORDER BY date ASC
"#,
    )
    .bind(api_key_id)
    .bind(start_date)
    .bind(end_date)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(row_to_stats_daily_sqlite).collect())
}

async fn list_stats_daily_range_postgres(
    pool: &PgPool,
    api_key_id: i64,
    start_date: &str,
    end_date: &str,
) -> Result<Vec<StatsDailyRow>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT date, api_key_id, request_success, request_failed,
       input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
       reasoning_output_tokens, usage_observed_requests,
       wait_time_ms, updated_at_ms
FROM stats_daily
WHERE api_key_id = $1
  AND date >= $2
  AND date <= $3
ORDER BY date ASC
"#,
    )
    .bind(api_key_id)
    .bind(start_date)
    .bind(end_date)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(row_to_stats_daily_postgres).collect())
}

async fn insert_request_logs_sqlite(
    pool: &SqlitePool,
    rows: &[RequestLogRow],
) -> Result<(), DbError> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    for r in rows {
        sqlx::query(
            r#"
INSERT INTO request_logs (
  id, time_ms, api_key_id, provider_id, endpoint_id, upstream_key_id,
  api_format, upstream_api_format, model, http_status, error_type, error_message,
  input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
  reasoning_output_tokens, usage_observed,
  price_version_id, price_tier_index,
  t_stream_ms, t_first_byte_ms, t_first_token_ms, duration_ms,
  span_kind, transport, parent_id, ws_session_id, routing_trace_json,
  requested_service_tier, upstream_service_tier, service_tier,
  ttft_source, requested_reasoning_effort, upstream_reasoning_effort,
  created_at_ms
) VALUES (
  ?, ?, ?, ?, ?, ?,
  ?, ?, ?, ?, ?, ?,
  ?, ?, ?, ?,
  ?, ?,
  ?, ?,
  ?, ?, ?, ?,
  ?, ?, ?, ?, ?,
  ?, ?, ?,
  ?, ?, ?,
  ?
)
"#,
        )
        .bind(&r.id)
        .bind(r.time_ms)
        .bind(r.api_key_id)
        .bind(r.provider_id)
        .bind(r.endpoint_id)
        .bind(r.upstream_key_id)
        .bind(&r.api_format)
        .bind(&r.upstream_api_format)
        .bind(&r.model)
        .bind(r.http_status)
        .bind(&r.error_type)
        .bind(&r.error_message)
        .bind(r.input_tokens)
        .bind(r.output_tokens)
        .bind(r.cache_read_input_tokens)
        .bind(r.cache_creation_input_tokens)
        .bind(r.reasoning_output_tokens)
        .bind(if r.usage_observed { 1_i64 } else { 0_i64 })
        .bind(r.price_version_id)
        .bind(r.price_tier_index)
        .bind(r.t_stream_ms)
        .bind(r.t_first_byte_ms)
        .bind(r.t_first_token_ms)
        .bind(r.duration_ms)
        .bind(&r.span_kind)
        .bind(&r.transport)
        .bind(&r.parent_id)
        .bind(&r.ws_session_id)
        .bind(
            r.routing_trace
                .as_ref()
                .and_then(|value| serde_json::to_string(value).ok()),
        )
        .bind(&r.requested_service_tier)
        .bind(&r.upstream_service_tier)
        .bind(&r.service_tier)
        .bind(&r.ttft_source)
        .bind(&r.requested_reasoning_effort)
        .bind(&r.upstream_reasoning_effort)
        .bind(r.created_at_ms)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn insert_request_logs_postgres(
    pool: &PgPool,
    rows: &[RequestLogRow],
) -> Result<(), DbError> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    for r in rows {
        sqlx::query(
            r#"
INSERT INTO request_logs (
  id, time_ms, api_key_id, provider_id, endpoint_id, upstream_key_id,
  api_format, upstream_api_format, model, http_status, error_type, error_message,
  input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
  reasoning_output_tokens, usage_observed,
  price_version_id, price_tier_index,
  t_stream_ms, t_first_byte_ms, t_first_token_ms, duration_ms,
  span_kind, transport, parent_id, ws_session_id, routing_trace_json,
  requested_service_tier, upstream_service_tier, service_tier,
  ttft_source, requested_reasoning_effort, upstream_reasoning_effort,
  created_at_ms
) VALUES (
  $1, $2, $3, $4, $5, $6,
  $7, $8, $9, $10, $11, $12,
  $13, $14, $15, $16,
  $17, $18,
  $19, $20,
  $21, $22, $23, $24,
  $25, $26, $27, $28, $29,
  $30, $31, $32,
  $33, $34, $35,
  $36
)
"#,
        )
        .bind(&r.id)
        .bind(r.time_ms)
        .bind(r.api_key_id)
        .bind(r.provider_id)
        .bind(r.endpoint_id)
        .bind(r.upstream_key_id)
        .bind(&r.api_format)
        .bind(&r.upstream_api_format)
        .bind(&r.model)
        .bind(r.http_status)
        .bind(&r.error_type)
        .bind(&r.error_message)
        .bind(r.input_tokens)
        .bind(r.output_tokens)
        .bind(r.cache_read_input_tokens)
        .bind(r.cache_creation_input_tokens)
        .bind(r.reasoning_output_tokens)
        .bind(r.usage_observed)
        .bind(r.price_version_id)
        .bind(r.price_tier_index)
        .bind(r.t_stream_ms)
        .bind(r.t_first_byte_ms)
        .bind(r.t_first_token_ms)
        .bind(r.duration_ms)
        .bind(&r.span_kind)
        .bind(&r.transport)
        .bind(&r.parent_id)
        .bind(&r.ws_session_id)
        .bind(
            r.routing_trace
                .as_ref()
                .and_then(|value| serde_json::to_string(value).ok()),
        )
        .bind(&r.requested_service_tier)
        .bind(&r.upstream_service_tier)
        .bind(&r.service_tier)
        .bind(&r.ttft_source)
        .bind(&r.requested_reasoning_effort)
        .bind(&r.upstream_reasoning_effort)
        .bind(r.created_at_ms)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn insert_stats_events_sqlite(
    pool: &SqlitePool,
    rows: &[StatsEventRow],
) -> Result<(), DbError> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    for r in rows {
        sqlx::query(
            r#"
INSERT INTO stats_events (
  id, time_ms, api_key_id, provider_id, endpoint_id, upstream_key_id,
  api_format, model, http_status, error_type,
  input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
  reasoning_output_tokens, usage_observed, price_version_id, price_tier_index,
  duration_ms, created_at_ms
) VALUES (
  ?, ?, ?, ?, ?, ?,
  ?, ?, ?, ?,
  ?, ?, ?, ?,
  ?, ?, ?, ?,
  ?, ?
)
"#,
        )
        .bind(&r.id)
        .bind(r.time_ms)
        .bind(r.api_key_id)
        .bind(r.provider_id)
        .bind(r.endpoint_id)
        .bind(r.upstream_key_id)
        .bind(&r.api_format)
        .bind(&r.model)
        .bind(r.http_status)
        .bind(&r.error_type)
        .bind(r.input_tokens)
        .bind(r.output_tokens)
        .bind(r.cache_read_input_tokens)
        .bind(r.cache_creation_input_tokens)
        .bind(r.reasoning_output_tokens)
        .bind(if r.usage_observed { 1_i64 } else { 0_i64 })
        .bind(r.price_version_id)
        .bind(r.price_tier_index)
        .bind(r.duration_ms)
        .bind(r.created_at_ms)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn insert_stats_events_postgres(
    pool: &PgPool,
    rows: &[StatsEventRow],
) -> Result<(), DbError> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    for r in rows {
        sqlx::query(
            r#"
INSERT INTO stats_events (
  id, time_ms, api_key_id, provider_id, endpoint_id, upstream_key_id,
  api_format, model, http_status, error_type,
  input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
  reasoning_output_tokens, usage_observed, price_version_id, price_tier_index,
  duration_ms, created_at_ms
) VALUES (
  $1, $2, $3, $4, $5, $6,
  $7, $8, $9, $10,
  $11, $12, $13, $14,
  $15, $16, $17, $18,
  $19, $20
)
"#,
        )
        .bind(&r.id)
        .bind(r.time_ms)
        .bind(r.api_key_id)
        .bind(r.provider_id)
        .bind(r.endpoint_id)
        .bind(r.upstream_key_id)
        .bind(&r.api_format)
        .bind(&r.model)
        .bind(r.http_status)
        .bind(&r.error_type)
        .bind(r.input_tokens)
        .bind(r.output_tokens)
        .bind(r.cache_read_input_tokens)
        .bind(r.cache_creation_input_tokens)
        .bind(r.reasoning_output_tokens)
        .bind(r.usage_observed)
        .bind(r.price_version_id)
        .bind(r.price_tier_index)
        .bind(r.duration_ms)
        .bind(r.created_at_ms)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

fn row_to_stats_overview_agg_sqlite(row: sqlx::sqlite::SqliteRow) -> StatsOverviewAggRow {
    StatsOverviewAggRow {
        request_success: row.get::<i64, _>("request_success"),
        request_failed: row.get::<i64, _>("request_failed"),
        input_tokens: row.get::<i64, _>("input_tokens"),
        output_tokens: row.get::<i64, _>("output_tokens"),
        cache_read_input_tokens: row.get::<i64, _>("cache_read_input_tokens"),
        cache_creation_input_tokens: row.get::<i64, _>("cache_creation_input_tokens"),
        reasoning_output_tokens: row.get::<i64, _>("reasoning_output_tokens"),
        usage_observed_requests: row.get::<i64, _>("usage_observed_requests"),
        wait_time_ms: row.get::<i64, _>("wait_time_ms"),
        latency_lt_500ms: row.get::<i64, _>("latency_lt_500ms"),
        latency_lt_1000ms: row.get::<i64, _>("latency_lt_1000ms"),
        latency_lt_2000ms: row.get::<i64, _>("latency_lt_2000ms"),
        latency_lt_5000ms: row.get::<i64, _>("latency_lt_5000ms"),
        latency_lt_15000ms: row.get::<i64, _>("latency_lt_15000ms"),
        latency_gte_15000ms: row.get::<i64, _>("latency_gte_15000ms"),
    }
}

fn row_to_stats_overview_agg_postgres(row: sqlx::postgres::PgRow) -> StatsOverviewAggRow {
    StatsOverviewAggRow {
        request_success: row.get::<i64, _>("request_success"),
        request_failed: row.get::<i64, _>("request_failed"),
        input_tokens: row.get::<i64, _>("input_tokens"),
        output_tokens: row.get::<i64, _>("output_tokens"),
        cache_read_input_tokens: row.get::<i64, _>("cache_read_input_tokens"),
        cache_creation_input_tokens: row.get::<i64, _>("cache_creation_input_tokens"),
        reasoning_output_tokens: row.get::<i64, _>("reasoning_output_tokens"),
        usage_observed_requests: row.get::<i64, _>("usage_observed_requests"),
        wait_time_ms: row.get::<i64, _>("wait_time_ms"),
        latency_lt_500ms: row.get::<i64, _>("latency_lt_500ms"),
        latency_lt_1000ms: row.get::<i64, _>("latency_lt_1000ms"),
        latency_lt_2000ms: row.get::<i64, _>("latency_lt_2000ms"),
        latency_lt_5000ms: row.get::<i64, _>("latency_lt_5000ms"),
        latency_lt_15000ms: row.get::<i64, _>("latency_lt_15000ms"),
        latency_gte_15000ms: row.get::<i64, _>("latency_gte_15000ms"),
    }
}

#[cfg(test)]
async fn aggregate_stats_events_range_sqlite(
    pool: &SqlitePool,
    time_from_ms: i64,
    time_to_ms: i64,
) -> Result<StatsOverviewAggRow, DbError> {
    let row = sqlx::query(
        r#"
SELECT
  COALESCE(SUM(CASE WHEN COALESCE(http_status, 500) < 400 AND error_type IS NULL THEN 1 ELSE 0 END), 0) AS request_success,
  COALESCE(SUM(CASE WHEN COALESCE(http_status, 500) >= 400 OR error_type IS NOT NULL THEN 1 ELSE 0 END), 0) AS request_failed,
  COALESCE(SUM(input_tokens), 0) AS input_tokens,
  COALESCE(SUM(output_tokens), 0) AS output_tokens,
  COALESCE(SUM(cache_read_input_tokens), 0) AS cache_read_input_tokens,
  COALESCE(SUM(cache_creation_input_tokens), 0) AS cache_creation_input_tokens,
  COALESCE(SUM(reasoning_output_tokens), 0) AS reasoning_output_tokens,
  COALESCE(SUM(CASE WHEN usage_observed != 0 THEN 1 ELSE 0 END), 0) AS usage_observed_requests,
  COALESCE(SUM(COALESCE(duration_ms, 0)), 0) AS wait_time_ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) < 500 THEN 1 ELSE 0 END), 0) AS latency_lt_500ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 500 AND COALESCE(duration_ms, 0) < 1000 THEN 1 ELSE 0 END), 0) AS latency_lt_1000ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 1000 AND COALESCE(duration_ms, 0) < 2000 THEN 1 ELSE 0 END), 0) AS latency_lt_2000ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 2000 AND COALESCE(duration_ms, 0) < 5000 THEN 1 ELSE 0 END), 0) AS latency_lt_5000ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 5000 AND COALESCE(duration_ms, 0) < 15000 THEN 1 ELSE 0 END), 0) AS latency_lt_15000ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 15000 THEN 1 ELSE 0 END), 0) AS latency_gte_15000ms
FROM stats_events
WHERE time_ms >= ? AND time_ms <= ?
"#,
    )
    .bind(time_from_ms)
    .bind(time_to_ms)
    .fetch_one(pool)
    .await?;
    Ok(row_to_stats_overview_agg_sqlite(row))
}

#[cfg(test)]
async fn aggregate_stats_events_range_postgres(
    pool: &PgPool,
    time_from_ms: i64,
    time_to_ms: i64,
) -> Result<StatsOverviewAggRow, DbError> {
    let row = sqlx::query(
        r#"
SELECT
  COALESCE(SUM(CASE WHEN COALESCE(http_status, 500) < 400 AND error_type IS NULL THEN 1 ELSE 0 END), 0)::BIGINT AS request_success,
  COALESCE(SUM(CASE WHEN COALESCE(http_status, 500) >= 400 OR error_type IS NOT NULL THEN 1 ELSE 0 END), 0)::BIGINT AS request_failed,
  COALESCE(SUM(input_tokens), 0)::BIGINT AS input_tokens,
  COALESCE(SUM(output_tokens), 0)::BIGINT AS output_tokens,
  COALESCE(SUM(cache_read_input_tokens), 0)::BIGINT AS cache_read_input_tokens,
  COALESCE(SUM(cache_creation_input_tokens), 0)::BIGINT AS cache_creation_input_tokens,
  COALESCE(SUM(reasoning_output_tokens), 0)::BIGINT AS reasoning_output_tokens,
  COALESCE(SUM(CASE WHEN usage_observed THEN 1 ELSE 0 END), 0)::BIGINT AS usage_observed_requests,
  COALESCE(SUM(COALESCE(duration_ms, 0)), 0)::BIGINT AS wait_time_ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) < 500 THEN 1 ELSE 0 END), 0)::BIGINT AS latency_lt_500ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 500 AND COALESCE(duration_ms, 0) < 1000 THEN 1 ELSE 0 END), 0)::BIGINT AS latency_lt_1000ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 1000 AND COALESCE(duration_ms, 0) < 2000 THEN 1 ELSE 0 END), 0)::BIGINT AS latency_lt_2000ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 2000 AND COALESCE(duration_ms, 0) < 5000 THEN 1 ELSE 0 END), 0)::BIGINT AS latency_lt_5000ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 5000 AND COALESCE(duration_ms, 0) < 15000 THEN 1 ELSE 0 END), 0)::BIGINT AS latency_lt_15000ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 15000 THEN 1 ELSE 0 END), 0)::BIGINT AS latency_gte_15000ms
FROM stats_events
WHERE time_ms >= $1 AND time_ms <= $2
"#,
    )
    .bind(time_from_ms)
    .bind(time_to_ms)
    .fetch_one(pool)
    .await?;
    Ok(row_to_stats_overview_agg_postgres(row))
}

#[cfg(test)]
async fn aggregate_pricing_usage_groups_sqlite(
    pool: &SqlitePool,
    time_from_ms: i64,
    time_to_ms: i64,
) -> Result<Vec<PricingUsageGroupRow>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT
  price_version_id,
  price_tier_index,
  COUNT(*) AS request_count,
  COALESCE(SUM(input_tokens), 0) AS input_tokens,
  COALESCE(SUM(output_tokens), 0) AS output_tokens,
  COALESCE(SUM(cache_read_input_tokens), 0) AS cache_read_input_tokens,
  COALESCE(SUM(cache_creation_input_tokens), 0) AS cache_creation_input_tokens
FROM stats_events
WHERE time_ms >= ? AND time_ms <= ? AND usage_observed != 0
GROUP BY
  price_version_id,
  price_tier_index,
  CASE WHEN input_tokens > 0 THEN 1 ELSE 0 END,
  CASE WHEN output_tokens > 0 THEN 1 ELSE 0 END,
  CASE WHEN cache_read_input_tokens > 0 THEN 1 ELSE 0 END,
  CASE WHEN cache_creation_input_tokens > 0 THEN 1 ELSE 0 END
ORDER BY price_version_id, price_tier_index
"#,
    )
    .bind(time_from_ms)
    .bind(time_to_ms)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|row| PricingUsageGroupRow {
            price_version_id: row.get::<Option<i64>, _>("price_version_id"),
            price_tier_index: row.get::<Option<i32>, _>("price_tier_index"),
            request_count: row.get::<i64, _>("request_count"),
            input_tokens: row.get::<i64, _>("input_tokens"),
            output_tokens: row.get::<i64, _>("output_tokens"),
            cache_read_input_tokens: row.get::<i64, _>("cache_read_input_tokens"),
            cache_creation_input_tokens: row.get::<i64, _>("cache_creation_input_tokens"),
        })
        .collect())
}

#[cfg(test)]
async fn aggregate_pricing_usage_groups_postgres(
    pool: &PgPool,
    time_from_ms: i64,
    time_to_ms: i64,
) -> Result<Vec<PricingUsageGroupRow>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT
  price_version_id,
  price_tier_index,
  COUNT(*)::BIGINT AS request_count,
  COALESCE(SUM(input_tokens), 0)::BIGINT AS input_tokens,
  COALESCE(SUM(output_tokens), 0)::BIGINT AS output_tokens,
  COALESCE(SUM(cache_read_input_tokens), 0)::BIGINT AS cache_read_input_tokens,
  COALESCE(SUM(cache_creation_input_tokens), 0)::BIGINT AS cache_creation_input_tokens
FROM stats_events
WHERE time_ms >= $1 AND time_ms <= $2 AND usage_observed
GROUP BY
  price_version_id,
  price_tier_index,
  input_tokens > 0,
  output_tokens > 0,
  cache_read_input_tokens > 0,
  cache_creation_input_tokens > 0
ORDER BY price_version_id, price_tier_index
"#,
    )
    .bind(time_from_ms)
    .bind(time_to_ms)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|row| PricingUsageGroupRow {
            price_version_id: row.get::<Option<i64>, _>("price_version_id"),
            price_tier_index: row.get::<Option<i32>, _>("price_tier_index"),
            request_count: row.get::<i64, _>("request_count"),
            input_tokens: row.get::<i64, _>("input_tokens"),
            output_tokens: row.get::<i64, _>("output_tokens"),
            cache_read_input_tokens: row.get::<i64, _>("cache_read_input_tokens"),
            cache_creation_input_tokens: row.get::<i64, _>("cache_creation_input_tokens"),
        })
        .collect())
}

async fn aggregate_stats_usage_breakdown_sqlite(
    pool: &SqlitePool,
    time_from_ms: i64,
    time_to_ms: i64,
    include_missing_usage: bool,
) -> Result<Vec<StatsUsageBreakdownRow>, DbError> {
    // Aggregate raw events by integer/model keys first, then LEFT JOIN upstream_providers
    // on the ~dozens of aggregated rows instead of probing per raw event row.
    let rows = sqlx::query(
        r#"
SELECT
  agg.usage_observed,
  agg.model,
  agg.provider_id,
  COALESCE(provider.name, '') AS provider_name,
  agg.price_version_id,
  agg.price_tier_index,
  agg.failed_requests,
  agg.duration_ms_sum,
  agg.request_count,
  agg.input_tokens,
  agg.output_tokens,
  agg.cache_read_input_tokens,
  agg.cache_creation_input_tokens
FROM (
  SELECT
    usage_observed,
    model,
    provider_id,
    NULLIF(price_version_id, 0) AS price_version_id,
    CASE WHEN price_tier_index < 0 THEN NULL ELSE price_tier_index END AS price_tier_index,
    ((CASE WHEN input_tokens > 0 THEN 1 ELSE 0 END)
     | (CASE WHEN output_tokens > 0 THEN 2 ELSE 0 END)
     | (CASE WHEN cache_read_input_tokens > 0 THEN 4 ELSE 0 END)
     | (CASE WHEN cache_creation_input_tokens > 0 THEN 8 ELSE 0 END)) AS token_mask,
    COUNT(CASE WHEN COALESCE(http_status, 500) >= 400 OR error_type IS NOT NULL THEN 1 END) AS failed_requests,
    COALESCE(SUM(COALESCE(duration_ms, 0)), 0) AS duration_ms_sum,
    COUNT(*) AS request_count,
    COALESCE(SUM(input_tokens), 0) AS input_tokens,
    COALESCE(SUM(output_tokens), 0) AS output_tokens,
    COALESCE(SUM(cache_read_input_tokens), 0) AS cache_read_input_tokens,
    COALESCE(SUM(cache_creation_input_tokens), 0) AS cache_creation_input_tokens
  FROM stats_events
  WHERE time_ms >= ? AND time_ms <= ? AND (? OR usage_observed != 0)
  GROUP BY 1, 2, 3, 4, 5, 6
) agg
LEFT JOIN upstream_providers provider ON provider.id = agg.provider_id
ORDER BY (agg.input_tokens + agg.output_tokens + agg.cache_read_input_tokens + agg.cache_creation_input_tokens) DESC,
         agg.model ASC, agg.provider_id ASC
"#,
    )
    .bind(time_from_ms)
    .bind(time_to_ms)
    .bind(include_missing_usage)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|row| StatsUsageBreakdownRow {
            usage_observed: row.get("usage_observed"),
            failed_requests: row.get("failed_requests"),
            duration_ms_sum: row.get("duration_ms_sum"),
            model: row.get::<Option<String>, _>("model"),
            provider_id: row.get::<Option<i64>, _>("provider_id"),
            provider_name: Some(row.get::<String, _>("provider_name"))
                .filter(|value| !value.is_empty()),
            price_version_id: row.get::<Option<i64>, _>("price_version_id"),
            price_tier_index: row.get::<Option<i32>, _>("price_tier_index"),
            request_count: row.get::<i64, _>("request_count"),
            input_tokens: row.get::<i64, _>("input_tokens"),
            output_tokens: row.get::<i64, _>("output_tokens"),
            cache_read_input_tokens: row.get::<i64, _>("cache_read_input_tokens"),
            cache_creation_input_tokens: row.get::<i64, _>("cache_creation_input_tokens"),
        })
        .collect())
}

async fn aggregate_stats_usage_breakdown_postgres(
    pool: &PgPool,
    time_from_ms: i64,
    time_to_ms: i64,
    include_missing_usage: bool,
) -> Result<Vec<StatsUsageBreakdownRow>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT
  agg.usage_observed,
  agg.model,
  agg.provider_id,
  COALESCE(provider.name, '') AS provider_name,
  agg.price_version_id,
  agg.price_tier_index,
  agg.failed_requests,
  agg.duration_ms_sum,
  agg.request_count,
  agg.input_tokens,
  agg.output_tokens,
  agg.cache_read_input_tokens,
  agg.cache_creation_input_tokens
FROM (
  SELECT
    usage_observed,
    model,
    provider_id,
    NULLIF(price_version_id, 0) AS price_version_id,
    CASE WHEN price_tier_index < 0 THEN NULL ELSE price_tier_index END AS price_tier_index,
    ((CASE WHEN input_tokens > 0 THEN 1 ELSE 0 END)
     | (CASE WHEN output_tokens > 0 THEN 2 ELSE 0 END)
     | (CASE WHEN cache_read_input_tokens > 0 THEN 4 ELSE 0 END)
     | (CASE WHEN cache_creation_input_tokens > 0 THEN 8 ELSE 0 END))::INTEGER AS token_mask,
    COUNT(CASE WHEN COALESCE(http_status, 500) >= 400 OR error_type IS NOT NULL THEN 1 END)::BIGINT AS failed_requests,
    COALESCE(SUM(COALESCE(duration_ms, 0)), 0)::BIGINT AS duration_ms_sum,
    COUNT(*)::BIGINT AS request_count,
    COALESCE(SUM(input_tokens), 0)::BIGINT AS input_tokens,
    COALESCE(SUM(output_tokens), 0)::BIGINT AS output_tokens,
    COALESCE(SUM(cache_read_input_tokens), 0)::BIGINT AS cache_read_input_tokens,
    COALESCE(SUM(cache_creation_input_tokens), 0)::BIGINT AS cache_creation_input_tokens
  FROM stats_events
  WHERE time_ms >= $1 AND time_ms <= $2 AND ($3 OR usage_observed)
  GROUP BY 1, 2, 3, 4, 5, 6
) agg
LEFT JOIN upstream_providers provider ON provider.id = agg.provider_id
ORDER BY (agg.input_tokens + agg.output_tokens + agg.cache_read_input_tokens + agg.cache_creation_input_tokens) DESC,
         agg.model ASC, agg.provider_id ASC
"#,
    )
    .bind(time_from_ms)
    .bind(time_to_ms)
    .bind(include_missing_usage)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|row| StatsUsageBreakdownRow {
            usage_observed: row.get("usage_observed"),
            failed_requests: row.get("failed_requests"),
            duration_ms_sum: row.get("duration_ms_sum"),
            model: row.get::<Option<String>, _>("model"),
            provider_id: row.get::<Option<i64>, _>("provider_id"),
            provider_name: Some(row.get::<String, _>("provider_name"))
                .filter(|value| !value.is_empty()),
            price_version_id: row.get::<Option<i64>, _>("price_version_id"),
            price_tier_index: row.get::<Option<i32>, _>("price_tier_index"),
            request_count: row.get::<i64, _>("request_count"),
            input_tokens: row.get::<i64, _>("input_tokens"),
            output_tokens: row.get::<i64, _>("output_tokens"),
            cache_read_input_tokens: row.get::<i64, _>("cache_read_input_tokens"),
            cache_creation_input_tokens: row.get::<i64, _>("cache_creation_input_tokens"),
        })
        .collect())
}

async fn aggregate_stats_provider_usage_totals_sqlite(
    pool: &SqlitePool,
) -> Result<Vec<StatsProviderUsageTotalsRow>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT
  provider_id,
  COALESCE(SUM(usage_observed_requests), 0) AS request_count,
  COALESCE(SUM(input_tokens), 0) AS input_tokens,
  COALESCE(SUM(output_tokens), 0) AS output_tokens,
  COALESCE(SUM(cache_read_input_tokens), 0) AS cache_read_input_tokens,
  COALESCE(SUM(cache_creation_input_tokens), 0) AS cache_creation_input_tokens,
  COALESCE(SUM(input_tokens + output_tokens + cache_read_input_tokens + cache_creation_input_tokens), 0) AS total_tokens
FROM stats_hourly
GROUP BY provider_id
"#,
    )
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|row| StatsProviderUsageTotalsRow {
            provider_id: row.get::<i64, _>("provider_id"),
            request_count: row.get::<i64, _>("request_count"),
            input_tokens: row.get::<i64, _>("input_tokens"),
            output_tokens: row.get::<i64, _>("output_tokens"),
            cache_read_input_tokens: row.get::<i64, _>("cache_read_input_tokens"),
            cache_creation_input_tokens: row.get::<i64, _>("cache_creation_input_tokens"),
            total_tokens: row.get::<i64, _>("total_tokens"),
        })
        .collect())
}

async fn aggregate_stats_provider_usage_totals_postgres(
    pool: &PgPool,
) -> Result<Vec<StatsProviderUsageTotalsRow>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT
  provider_id,
  COALESCE(SUM(usage_observed_requests), 0)::BIGINT AS request_count,
  COALESCE(SUM(input_tokens), 0)::BIGINT AS input_tokens,
  COALESCE(SUM(output_tokens), 0)::BIGINT AS output_tokens,
  COALESCE(SUM(cache_read_input_tokens), 0)::BIGINT AS cache_read_input_tokens,
  COALESCE(SUM(cache_creation_input_tokens), 0)::BIGINT AS cache_creation_input_tokens,
  COALESCE(SUM(input_tokens::BIGINT + output_tokens::BIGINT + cache_read_input_tokens::BIGINT + cache_creation_input_tokens::BIGINT), 0)::BIGINT AS total_tokens
FROM stats_hourly
GROUP BY provider_id
"#,
    )
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|row| StatsProviderUsageTotalsRow {
            provider_id: row.get::<i64, _>("provider_id"),
            request_count: row.get::<i64, _>("request_count"),
            input_tokens: row.get::<i64, _>("input_tokens"),
            output_tokens: row.get::<i64, _>("output_tokens"),
            cache_read_input_tokens: row.get::<i64, _>("cache_read_input_tokens"),
            cache_creation_input_tokens: row.get::<i64, _>("cache_creation_input_tokens"),
            total_tokens: row.get::<i64, _>("total_tokens"),
        })
        .collect())
}

async fn aggregate_stats_upstream_key_usage_totals_sqlite(
    pool: &SqlitePool,
    provider_id: i64,
) -> Result<Vec<StatsUpstreamKeyUsageRow>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT
  upstream_key_id,
  COALESCE(SUM(request_success), 0) AS request_success,
  COALESCE(SUM(request_failed), 0) AS request_failed,
  COALESCE(SUM(input_tokens + output_tokens + cache_read_input_tokens + cache_creation_input_tokens), 0) AS total_tokens,
  MAX(bucket_ms) AS last_bucket_ms
FROM stats_hourly
WHERE provider_id = ? AND upstream_key_id > 0
GROUP BY upstream_key_id
"#,
    )
    .bind(provider_id)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|row| StatsUpstreamKeyUsageRow {
            upstream_key_id: row.get::<i64, _>("upstream_key_id"),
            request_success: row.get::<i64, _>("request_success"),
            request_failed: row.get::<i64, _>("request_failed"),
            total_tokens: row.get::<i64, _>("total_tokens"),
            last_bucket_ms: row.get::<Option<i64>, _>("last_bucket_ms"),
        })
        .collect())
}

async fn aggregate_stats_upstream_key_usage_totals_postgres(
    pool: &PgPool,
    provider_id: i64,
) -> Result<Vec<StatsUpstreamKeyUsageRow>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT
  upstream_key_id,
  COALESCE(SUM(request_success), 0)::BIGINT AS request_success,
  COALESCE(SUM(request_failed), 0)::BIGINT AS request_failed,
  COALESCE(SUM(input_tokens::BIGINT + output_tokens::BIGINT + cache_read_input_tokens::BIGINT + cache_creation_input_tokens::BIGINT), 0)::BIGINT AS total_tokens,
  MAX(bucket_ms)::BIGINT AS last_bucket_ms
FROM stats_hourly
WHERE provider_id = $1 AND upstream_key_id > 0
GROUP BY upstream_key_id
"#,
    )
    .bind(provider_id)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|row| StatsUpstreamKeyUsageRow {
            upstream_key_id: row.get::<i64, _>("upstream_key_id"),
            request_success: row.get::<i64, _>("request_success"),
            request_failed: row.get::<i64, _>("request_failed"),
            total_tokens: row.get::<i64, _>("total_tokens"),
            last_bucket_ms: row.get::<Option<i64>, _>("last_bucket_ms"),
        })
        .collect())
}

async fn list_pricing_reconciliation_keys_sqlite(
    pool: &SqlitePool,
    time_from_ms: i64,
    time_to_ms: i64,
    incomplete_version_ids: &[i64],
) -> Result<Vec<PricingReconciliationKeyRow>, DbError> {
    const UNPRICED_ONLY_SQL: &str = r#"
SELECT
  provider_id,
  model,
  price_version_id,
  price_tier_index,
  CASE WHEN input_tokens > 0 THEN 1 ELSE 0 END AS has_input_tokens,
  CASE WHEN output_tokens > 0 THEN 1 ELSE 0 END AS has_output_tokens,
  CASE WHEN cache_read_input_tokens > 0 THEN 1 ELSE 0 END AS has_cache_read_input_tokens,
  CASE WHEN cache_creation_input_tokens > 0 THEN 1 ELSE 0 END AS has_cache_creation_input_tokens
FROM (
  SELECT
    provider_id, model, price_version_id, price_tier_index,
    input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens
  FROM stats_events
  WHERE time_ms >= ? AND time_ms <= ?
    AND usage_observed != 0
    AND model IS NOT NULL
    AND (price_version_id IS NULL OR price_version_id <= 0 OR price_tier_index IS NULL OR price_tier_index < 0)
    AND TRIM(model) != ''
  UNION ALL
  SELECT
    provider_id, model, price_version_id, price_tier_index,
    input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens
  FROM request_logs
  WHERE time_ms >= ? AND time_ms <= ?
    AND usage_observed != 0
    AND model IS NOT NULL
    AND span_kind IN ('request', 'ws_turn')
    AND (price_version_id IS NULL OR price_version_id <= 0 OR price_tier_index IS NULL OR price_tier_index < 0)
    AND TRIM(model) != ''
)
GROUP BY 1, 2, 3, 4, 5, 6, 7, 8
ORDER BY 1, 2, 3, 4
"#;

    let rows = if incomplete_version_ids.is_empty() {
        sqlx::query(UNPRICED_ONLY_SQL)
            .bind(time_from_ms)
            .bind(time_to_ms)
            .bind(time_from_ms)
            .bind(time_to_ms)
            .fetch_all(pool)
            .await?
    } else {
        let mut qb = QueryBuilder::<Sqlite>::new(
            r#"
SELECT
  provider_id,
  model,
  price_version_id,
  price_tier_index,
  CASE WHEN input_tokens > 0 THEN 1 ELSE 0 END AS has_input_tokens,
  CASE WHEN output_tokens > 0 THEN 1 ELSE 0 END AS has_output_tokens,
  CASE WHEN cache_read_input_tokens > 0 THEN 1 ELSE 0 END AS has_cache_read_input_tokens,
  CASE WHEN cache_creation_input_tokens > 0 THEN 1 ELSE 0 END AS has_cache_creation_input_tokens
FROM (
  SELECT provider_id, model, price_version_id, price_tier_index,
         input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens
  FROM stats_events
  WHERE time_ms >= "#,
        );
        qb.push_bind(time_from_ms)
            .push(" AND time_ms <= ")
            .push_bind(time_to_ms)
            .push(" AND usage_observed != 0 AND model IS NOT NULL AND (price_version_id IS NULL OR price_version_id <= 0 OR price_tier_index IS NULL OR price_tier_index < 0) AND TRIM(model) != '' UNION ALL SELECT provider_id, model, price_version_id, price_tier_index, input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens FROM request_logs WHERE time_ms >= ")
            .push_bind(time_from_ms)
            .push(" AND time_ms <= ")
            .push_bind(time_to_ms)
            .push(" AND usage_observed != 0 AND model IS NOT NULL AND span_kind IN ('request', 'ws_turn') AND (price_version_id IS NULL OR price_version_id <= 0 OR price_tier_index IS NULL OR price_tier_index < 0) AND TRIM(model) != '' UNION ALL SELECT provider_id, model, price_version_id, price_tier_index, input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens FROM stats_events WHERE time_ms >= ")
            .push_bind(time_from_ms)
            .push(" AND time_ms <= ")
            .push_bind(time_to_ms)
            .push(" AND usage_observed != 0 AND model IS NOT NULL AND price_version_id IN (");
        {
            let mut sep = qb.separated(", ");
            for id in incomplete_version_ids {
                sep.push_bind(*id);
            }
        }
        qb.push(") AND TRIM(model) != '' UNION ALL SELECT provider_id, model, price_version_id, price_tier_index, input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens FROM request_logs WHERE time_ms >= ")
            .push_bind(time_from_ms)
            .push(" AND time_ms <= ")
            .push_bind(time_to_ms)
            .push(" AND usage_observed != 0 AND model IS NOT NULL AND span_kind IN ('request', 'ws_turn') AND price_version_id IN (");
        {
            let mut sep = qb.separated(", ");
            for id in incomplete_version_ids {
                sep.push_bind(*id);
            }
        }
        qb.push(") AND TRIM(model) != '') GROUP BY 1, 2, 3, 4, 5, 6, 7, 8 ORDER BY 1, 2, 3, 4");
        qb.build().persistent(false).fetch_all(pool).await?
    };

    Ok(rows
        .into_iter()
        .map(|row| PricingReconciliationKeyRow {
            provider_id: row.get::<Option<i64>, _>("provider_id"),
            model: row.get::<String, _>("model"),
            price_version_id: row.get::<Option<i64>, _>("price_version_id"),
            price_tier_index: row.get::<Option<i32>, _>("price_tier_index"),
            has_input_tokens: row.get::<i64, _>("has_input_tokens") != 0,
            has_output_tokens: row.get::<i64, _>("has_output_tokens") != 0,
            has_cache_read_input_tokens: row.get::<i64, _>("has_cache_read_input_tokens") != 0,
            has_cache_creation_input_tokens: row.get::<i64, _>("has_cache_creation_input_tokens")
                != 0,
        })
        .collect())
}

async fn list_pricing_reconciliation_keys_postgres(
    pool: &PgPool,
    time_from_ms: i64,
    time_to_ms: i64,
    incomplete_version_ids: &[i64],
) -> Result<Vec<PricingReconciliationKeyRow>, DbError> {
    const UNPRICED_ONLY_SQL: &str = r#"
SELECT
  provider_id,
  model,
  price_version_id,
  price_tier_index,
  input_tokens > 0 AS has_input_tokens,
  output_tokens > 0 AS has_output_tokens,
  cache_read_input_tokens > 0 AS has_cache_read_input_tokens,
  cache_creation_input_tokens > 0 AS has_cache_creation_input_tokens
FROM (
  SELECT
    provider_id, model, price_version_id, price_tier_index,
    input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens
  FROM stats_events
  WHERE time_ms >= $1 AND time_ms <= $2
    AND usage_observed
    AND model IS NOT NULL
    AND (price_version_id IS NULL OR price_version_id <= 0 OR price_tier_index IS NULL OR price_tier_index < 0)
    AND BTRIM(model) != ''
  UNION ALL
  SELECT
    provider_id, model, price_version_id, price_tier_index,
    input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens
  FROM request_logs
  WHERE time_ms >= $1 AND time_ms <= $2
    AND usage_observed
    AND model IS NOT NULL
    AND span_kind IN ('request', 'ws_turn')
    AND (price_version_id IS NULL OR price_version_id <= 0 OR price_tier_index IS NULL OR price_tier_index < 0)
    AND BTRIM(model) != ''
) AS pricing_rows
GROUP BY 1, 2, 3, 4, 5, 6, 7, 8
ORDER BY 1, 2, 3, 4
"#;

    let rows = if incomplete_version_ids.is_empty() {
        sqlx::query(UNPRICED_ONLY_SQL)
            .bind(time_from_ms)
            .bind(time_to_ms)
            .fetch_all(pool)
            .await?
    } else {
        let mut qb = QueryBuilder::<Postgres>::new(
            r#"
SELECT
  provider_id,
  model,
  price_version_id,
  price_tier_index,
  input_tokens > 0 AS has_input_tokens,
  output_tokens > 0 AS has_output_tokens,
  cache_read_input_tokens > 0 AS has_cache_read_input_tokens,
  cache_creation_input_tokens > 0 AS has_cache_creation_input_tokens
FROM (
  SELECT provider_id, model, price_version_id, price_tier_index,
         input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens
  FROM stats_events
  WHERE time_ms >= "#,
        );
        qb.push_bind(time_from_ms)
            .push(" AND time_ms <= ")
            .push_bind(time_to_ms)
            .push(" AND usage_observed AND model IS NOT NULL AND (price_version_id IS NULL OR price_version_id <= 0 OR price_tier_index IS NULL OR price_tier_index < 0) AND BTRIM(model) != '' UNION ALL SELECT provider_id, model, price_version_id, price_tier_index, input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens FROM request_logs WHERE time_ms >= ")
            .push_bind(time_from_ms)
            .push(" AND time_ms <= ")
            .push_bind(time_to_ms)
            .push(" AND usage_observed AND model IS NOT NULL AND span_kind IN ('request', 'ws_turn') AND (price_version_id IS NULL OR price_version_id <= 0 OR price_tier_index IS NULL OR price_tier_index < 0) AND BTRIM(model) != '' UNION ALL SELECT provider_id, model, price_version_id, price_tier_index, input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens FROM stats_events WHERE time_ms >= ")
            .push_bind(time_from_ms)
            .push(" AND time_ms <= ")
            .push_bind(time_to_ms)
            .push(" AND usage_observed AND model IS NOT NULL AND price_version_id IN (");
        {
            let mut sep = qb.separated(", ");
            for id in incomplete_version_ids {
                sep.push_bind(*id);
            }
        }
        qb.push(") AND BTRIM(model) != '' UNION ALL SELECT provider_id, model, price_version_id, price_tier_index, input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens FROM request_logs WHERE time_ms >= ")
            .push_bind(time_from_ms)
            .push(" AND time_ms <= ")
            .push_bind(time_to_ms)
            .push(" AND usage_observed AND model IS NOT NULL AND span_kind IN ('request', 'ws_turn') AND price_version_id IN (");
        {
            let mut sep = qb.separated(", ");
            for id in incomplete_version_ids {
                sep.push_bind(*id);
            }
        }
        qb.push(") AND BTRIM(model) != '') AS pricing_rows GROUP BY 1, 2, 3, 4, 5, 6, 7, 8 ORDER BY 1, 2, 3, 4");
        qb.build().persistent(false).fetch_all(pool).await?
    };

    Ok(rows
        .into_iter()
        .map(|row| PricingReconciliationKeyRow {
            provider_id: row.get::<Option<i64>, _>("provider_id"),
            model: row.get::<String, _>("model"),
            price_version_id: row.get::<Option<i64>, _>("price_version_id"),
            price_tier_index: row.get::<Option<i32>, _>("price_tier_index"),
            has_input_tokens: row.get::<bool, _>("has_input_tokens"),
            has_output_tokens: row.get::<bool, _>("has_output_tokens"),
            has_cache_read_input_tokens: row.get::<bool, _>("has_cache_read_input_tokens"),
            has_cache_creation_input_tokens: row.get::<bool, _>("has_cache_creation_input_tokens"),
        })
        .collect())
}

fn push_sqlite_reconciliation_filters<'a>(
    query: &mut QueryBuilder<'a, Sqlite>,
    table: &'static str,
    key: &'a PricingReconciliationKeyRow,
    time_from_ms: i64,
    time_to_ms: i64,
) {
    query
        .push(" WHERE time_ms >= ")
        .push_bind(time_from_ms)
        .push(" AND time_ms <= ")
        .push_bind(time_to_ms)
        .push(" AND usage_observed != 0 AND model = ")
        .push_bind(&key.model);
    if table == "request_logs" {
        query.push(" AND span_kind IN ('request', 'ws_turn')");
    }
    match key.provider_id {
        Some(provider_id) => {
            query.push(" AND provider_id = ").push_bind(provider_id);
        }
        None => {
            query.push(" AND provider_id IS NULL");
        }
    }
    match key.price_version_id {
        Some(version_id) => {
            query.push(" AND price_version_id = ").push_bind(version_id);
        }
        None => {
            query.push(" AND price_version_id IS NULL");
        }
    }
    match key.price_tier_index {
        Some(tier_index) => {
            query.push(" AND price_tier_index = ").push_bind(tier_index);
        }
        None => {
            query.push(" AND price_tier_index IS NULL");
        }
    }
    for (column, has_tokens) in [
        ("input_tokens", key.has_input_tokens),
        ("output_tokens", key.has_output_tokens),
        ("cache_read_input_tokens", key.has_cache_read_input_tokens),
        (
            "cache_creation_input_tokens",
            key.has_cache_creation_input_tokens,
        ),
    ] {
        query
            .push(" AND ")
            .push(column)
            .push(if has_tokens { " > 0" } else { " <= 0" });
    }
}

fn push_postgres_reconciliation_filters<'a>(
    query: &mut QueryBuilder<'a, Postgres>,
    table: &'static str,
    key: &'a PricingReconciliationKeyRow,
    time_from_ms: i64,
    time_to_ms: i64,
) {
    query
        .push(" WHERE time_ms >= ")
        .push_bind(time_from_ms)
        .push(" AND time_ms <= ")
        .push_bind(time_to_ms)
        .push(" AND usage_observed AND model = ")
        .push_bind(&key.model);
    if table == "request_logs" {
        query.push(" AND span_kind IN ('request', 'ws_turn')");
    }
    match key.provider_id {
        Some(provider_id) => {
            query.push(" AND provider_id = ").push_bind(provider_id);
        }
        None => {
            query.push(" AND provider_id IS NULL");
        }
    }
    match key.price_version_id {
        Some(version_id) => {
            query.push(" AND price_version_id = ").push_bind(version_id);
        }
        None => {
            query.push(" AND price_version_id IS NULL");
        }
    }
    match key.price_tier_index {
        Some(tier_index) => {
            query.push(" AND price_tier_index = ").push_bind(tier_index);
        }
        None => {
            query.push(" AND price_tier_index IS NULL");
        }
    }
    for (column, has_tokens) in [
        ("input_tokens", key.has_input_tokens),
        ("output_tokens", key.has_output_tokens),
        ("cache_read_input_tokens", key.has_cache_read_input_tokens),
        (
            "cache_creation_input_tokens",
            key.has_cache_creation_input_tokens,
        ),
    ] {
        query
            .push(" AND ")
            .push(column)
            .push(if has_tokens { " > 0" } else { " <= 0" });
    }
}

async fn rebind_pricing_usage_group_sqlite(
    pool: &SqlitePool,
    key: &PricingReconciliationKeyRow,
    price: &PriceVersion,
    time_from_ms: i64,
    time_to_ms: i64,
) -> Result<u64, DbError> {
    let mut tx = pool.begin().await?;
    let mut rebound_requests = 0;
    for table in ["stats_events", "request_logs"] {
        let mut query = QueryBuilder::<Sqlite>::new("UPDATE ");
        query
            .push(table)
            .push(" SET price_version_id = ")
            .push_bind(price.id)
            .push(", price_tier_index = ");
        push_sqlite_price_tier_case(&mut query, price);
        push_sqlite_reconciliation_filters(&mut query, table, key, time_from_ms, time_to_ms);
        let result = query.build().persistent(false).execute(&mut *tx).await?;
        if table == "stats_events" {
            rebound_requests = result.rows_affected();
        }
    }
    tx.commit().await?;
    Ok(rebound_requests)
}

async fn rebind_pricing_usage_group_postgres(
    pool: &PgPool,
    key: &PricingReconciliationKeyRow,
    price: &PriceVersion,
    time_from_ms: i64,
    time_to_ms: i64,
) -> Result<u64, DbError> {
    let mut tx = pool.begin().await?;
    let mut rebound_requests = 0;
    for table in ["stats_events", "request_logs"] {
        let mut query = QueryBuilder::<Postgres>::new("UPDATE ");
        query
            .push(table)
            .push(" SET price_version_id = ")
            .push_bind(price.id)
            .push(", price_tier_index = ");
        push_postgres_price_tier_case(&mut query, price);
        push_postgres_reconciliation_filters(&mut query, table, key, time_from_ms, time_to_ms);
        let result = query.build().persistent(false).execute(&mut *tx).await?;
        if table == "stats_events" {
            rebound_requests = result.rows_affected();
        }
    }
    tx.commit().await?;
    Ok(rebound_requests)
}

fn push_sqlite_price_tier_case(query: &mut QueryBuilder<'_, Sqlite>, price: &PriceVersion) {
    if price.card.tiers.is_empty() {
        query.push("0");
        return;
    }
    const TOTAL_INPUT: &str = "(MAX(input_tokens, 0) + MAX(cache_read_input_tokens, 0) + MAX(cache_creation_input_tokens, 0))";
    query.push("CASE");
    for (index, tier) in price.card.tiers.iter().enumerate().rev() {
        query
            .push(" WHEN ")
            .push(TOTAL_INPUT)
            .push(" > ")
            .push_bind(tier.over_total_input_tokens)
            .push(" THEN ")
            .push_bind(index as i32 + 1);
    }
    query.push(" ELSE 0 END");
}

fn push_postgres_price_tier_case(query: &mut QueryBuilder<'_, Postgres>, price: &PriceVersion) {
    if price.card.tiers.is_empty() {
        query.push("0");
        return;
    }
    const TOTAL_INPUT: &str = "(GREATEST(input_tokens, 0) + GREATEST(cache_read_input_tokens, 0) + GREATEST(cache_creation_input_tokens, 0))";
    query.push("CASE");
    for (index, tier) in price.card.tiers.iter().enumerate().rev() {
        query
            .push(" WHEN ")
            .push(TOTAL_INPUT)
            .push(" > ")
            .push_bind(tier.over_total_input_tokens)
            .push(" THEN ")
            .push_bind(index as i32 + 1);
    }
    query.push(" ELSE 0 END");
}

async fn list_request_logs_before_sqlite(
    pool: &SqlitePool,
    cutoff_time_ms: i64,
    limit: i64,
) -> Result<Vec<RequestLogRow>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT
  id, time_ms, api_key_id, provider_id, endpoint_id, upstream_key_id,
  api_format, upstream_api_format, model, http_status, error_type, error_message,
  input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
  reasoning_output_tokens, usage_observed,
  price_version_id, price_tier_index,
  t_stream_ms, t_first_byte_ms, t_first_token_ms, duration_ms,
  span_kind, transport, parent_id, ws_session_id, routing_trace_json,
  requested_service_tier, upstream_service_tier, service_tier,
  ttft_source, requested_reasoning_effort, upstream_reasoning_effort,
  created_at_ms
	FROM request_logs
	WHERE time_ms < ?
	ORDER BY time_ms ASC, id ASC
	LIMIT ?
	"#,
    )
    .bind(cutoff_time_ms)
    .bind(limit.max(1))
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(row_to_request_log_sqlite).collect())
}

async fn delete_request_logs_before_sqlite(
    pool: &SqlitePool,
    cutoff_time_ms: i64,
    limit: i64,
) -> Result<u64, DbError> {
    let result = sqlx::query(
        r#"
	DELETE FROM request_logs
	WHERE id IN (
	  SELECT id FROM request_logs
	  WHERE time_ms < ?
	  ORDER BY time_ms ASC, id ASC
	  LIMIT ?
	)
	"#,
    )
    .bind(cutoff_time_ms)
    .bind(limit.max(1))
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

async fn delete_stats_events_before_sqlite(
    pool: &SqlitePool,
    cutoff_time_ms: i64,
    limit: i64,
) -> Result<u64, DbError> {
    let result = sqlx::query(
        r#"
DELETE FROM stats_events
WHERE id IN (
  SELECT id FROM stats_events
  WHERE time_ms < ?
  ORDER BY time_ms ASC, id ASC
  LIMIT ?
)
"#,
    )
    .bind(cutoff_time_ms)
    .bind(limit.max(1))
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

async fn list_request_logs_before_postgres(
    pool: &PgPool,
    cutoff_time_ms: i64,
    limit: i64,
) -> Result<Vec<RequestLogRow>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT
  id, time_ms, api_key_id, provider_id, endpoint_id, upstream_key_id,
  api_format, upstream_api_format, model, http_status, error_type, error_message,
  input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
  reasoning_output_tokens, usage_observed,
  price_version_id, price_tier_index,
  t_stream_ms, t_first_byte_ms, t_first_token_ms, duration_ms,
  span_kind, transport, parent_id, ws_session_id, routing_trace_json,
  requested_service_tier, upstream_service_tier, service_tier,
  ttft_source, requested_reasoning_effort, upstream_reasoning_effort,
  created_at_ms
	FROM request_logs
	WHERE time_ms < $1
	ORDER BY time_ms ASC, id ASC
	LIMIT $2
	"#,
    )
    .bind(cutoff_time_ms)
    .bind(limit.max(1))
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(row_to_request_log_postgres).collect())
}

async fn delete_request_logs_before_postgres(
    pool: &PgPool,
    cutoff_time_ms: i64,
    limit: i64,
) -> Result<u64, DbError> {
    let result = sqlx::query(
        r#"
	DELETE FROM request_logs
	WHERE id IN (
	  SELECT id FROM request_logs
	  WHERE time_ms < $1
	  ORDER BY time_ms ASC, id ASC
	  LIMIT $2
	)
	"#,
    )
    .bind(cutoff_time_ms)
    .bind(limit.max(1))
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

async fn delete_stats_events_before_postgres(
    pool: &PgPool,
    cutoff_time_ms: i64,
    limit: i64,
) -> Result<u64, DbError> {
    let result = sqlx::query(
        r#"
DELETE FROM stats_events
WHERE id IN (
  SELECT id FROM stats_events
  WHERE time_ms < $1
  ORDER BY time_ms ASC, id ASC
  LIMIT $2
)
"#,
    )
    .bind(cutoff_time_ms)
    .bind(limit.max(1))
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

async fn delete_stats_daily_before_sqlite(
    pool: &SqlitePool,
    cutoff_date: &str,
    limit: i64,
) -> Result<u64, DbError> {
    let result = sqlx::query(
        r#"
DELETE FROM stats_daily
WHERE rowid IN (
  SELECT rowid FROM stats_daily
  WHERE date < ?
  ORDER BY date ASC, api_key_id ASC
  LIMIT ?
)
"#,
    )
    .bind(cutoff_date)
    .bind(limit.max(1))
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

async fn delete_stats_daily_before_postgres(
    pool: &PgPool,
    cutoff_date: &str,
    limit: i64,
) -> Result<u64, DbError> {
    let result = sqlx::query(
        r#"
DELETE FROM stats_daily
WHERE (date, api_key_id) IN (
  SELECT date, api_key_id FROM stats_daily
  WHERE date < $1
  ORDER BY date ASC, api_key_id ASC
  LIMIT $2
)
"#,
    )
    .bind(cutoff_date)
    .bind(limit.max(1))
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

async fn list_request_logs_sqlite(
    pool: &SqlitePool,
    offset: i64,
    limit: i64,
    filter: &RequestLogFilter,
) -> Result<Vec<RequestLogRow>, DbError> {
    let mut qb = QueryBuilder::<Sqlite>::new(format!(
        "SELECT {REQUEST_LOG_SELECT_COLUMNS} FROM request_logs"
    ));
    append_request_logs_joins_sqlite(&mut qb, filter);
    append_request_logs_filters_sqlite(&mut qb, filter);
    qb.push(" ORDER BY request_logs.time_ms DESC LIMIT ");
    qb.push_bind(limit);
    qb.push(" OFFSET ");
    qb.push_bind(offset);

    let rows = qb.build().fetch_all(pool).await?;
    Ok(rows.into_iter().map(row_to_request_log_sqlite).collect())
}

async fn list_request_logs_postgres(
    pool: &PgPool,
    offset: i64,
    limit: i64,
    filter: &RequestLogFilter,
) -> Result<Vec<RequestLogRow>, DbError> {
    let mut qb = QueryBuilder::<Postgres>::new(format!(
        "SELECT {REQUEST_LOG_SELECT_COLUMNS} FROM request_logs"
    ));
    append_request_logs_joins_postgres(&mut qb, filter);
    append_request_logs_filters_postgres(&mut qb, filter);
    qb.push(" ORDER BY request_logs.time_ms DESC LIMIT ");
    qb.push_bind(limit);
    qb.push(" OFFSET ");
    qb.push_bind(offset);

    let rows = qb.build().fetch_all(pool).await?;
    Ok(rows.into_iter().map(row_to_request_log_postgres).collect())
}

fn append_request_logs_joins_sqlite(qb: &mut QueryBuilder<'_, Sqlite>, filter: &RequestLogFilter) {
    if filter.api_key_log_enabled.is_some() {
        qb.push(" JOIN api_keys ak ON ak.id = request_logs.api_key_id");
    }
}

fn append_request_logs_filters_sqlite(
    qb: &mut QueryBuilder<'_, Sqlite>,
    filter: &RequestLogFilter,
) {
    let mut has_where = false;

    if let Some(query) = filter
        .query
        .as_ref()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        let pattern = format!("%{query}%");
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("(");
        qb.push("request_logs.id LIKE ");
        qb.push_bind(pattern.clone());
        qb.push(" OR request_logs.model LIKE ");
        qb.push_bind(pattern.clone());
        qb.push(" OR request_logs.error_type LIKE ");
        qb.push_bind(pattern.clone());
        qb.push(" OR request_logs.error_message LIKE ");
        qb.push_bind(pattern.clone());
        qb.push(" OR request_logs.transport LIKE ");
        qb.push_bind(pattern.clone());
        qb.push(" OR request_logs.span_kind LIKE ");
        qb.push_bind(pattern);
        qb.push(")");
    }
    if let Some(model) = filter
        .model
        .as_ref()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("model LIKE ");
        qb.push_bind(format!("%{model}%"));
    }
    if let Some(provider_id) = filter.provider_id {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("provider_id = ");
        qb.push_bind(provider_id);
    }
    if let Some(endpoint_id) = filter.endpoint_id {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("endpoint_id = ");
        qb.push_bind(endpoint_id);
    }
    if let Some(upstream_key_id) = filter.upstream_key_id {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("upstream_key_id = ");
        qb.push_bind(upstream_key_id);
    }
    if let Some(api_key_id) = filter.api_key_id {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("api_key_id = ");
        qb.push_bind(api_key_id);
    }
    if let Some(api_key_log_enabled) = filter.api_key_log_enabled {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("ak.log_enabled = ");
        qb.push_bind(if api_key_log_enabled { 1_i64 } else { 0_i64 });
    }
    if let Some(api_format) = filter
        .api_format
        .as_ref()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("api_format = ");
        qb.push_bind(api_format);
    }
    if let Some(error_type) = filter
        .error_type
        .as_ref()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("error_type LIKE ");
        qb.push_bind(format!("%{error_type}%"));
    }
    if let Some(status_class) = filter.status_class {
        let start = (status_class as i64) * 100;
        let end = start + 100;
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("http_status >= ");
        qb.push_bind(start);
        qb.push(" AND http_status < ");
        qb.push_bind(end);
    }
    if let Some(status_filter) = filter.status_filter {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        match status_filter {
            RequestLogStatusFilter::Anomaly => {
                qb.push("(request_logs.http_status >= 400 OR (request_logs.error_type IS NOT NULL AND TRIM(request_logs.error_type) <> ''))");
            }
            RequestLogStatusFilter::StreamAnomaly2xx => {
                qb.push("(request_logs.http_status >= 200 AND request_logs.http_status < 300 AND request_logs.error_type IS NOT NULL AND TRIM(request_logs.error_type) <> '')");
            }
        }
    }
    if let Some(time_from_ms) = filter.time_from_ms {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("time_ms >= ");
        qb.push_bind(time_from_ms);
    }
    if let Some(time_to_ms) = filter.time_to_ms {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("time_ms <= ");
        qb.push_bind(time_to_ms);
    }
    if let Some(duration_ms_min) = filter.duration_ms_min {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("duration_ms >= ");
        qb.push_bind(duration_ms_min);
    }
    if let Some(duration_ms_max) = filter.duration_ms_max {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("duration_ms <= ");
        qb.push_bind(duration_ms_max);
    }
    if let Some(total_tokens_min) = filter.total_tokens_min {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("(input_tokens + output_tokens + cache_read_input_tokens + cache_creation_input_tokens) >= ");
        qb.push_bind(total_tokens_min);
    }
    if let Some(total_tokens_max) = filter.total_tokens_max {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("(input_tokens + output_tokens + cache_read_input_tokens + cache_creation_input_tokens) <= ");
        qb.push_bind(total_tokens_max);
    }
    if let Some(usage_observed) = filter.usage_observed {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("usage_observed = ");
        qb.push_bind(if usage_observed { 1_i64 } else { 0_i64 });
    }
    if let Some(reasoning_output_tokens_min) = filter.reasoning_output_tokens_min {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("reasoning_output_tokens >= ");
        qb.push_bind(reasoning_output_tokens_min);
    }
    if let Some(reasoning_output_tokens_max) = filter.reasoning_output_tokens_max {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("reasoning_output_tokens <= ");
        qb.push_bind(reasoning_output_tokens_max);
    }
    if let Some(cache_read_input_tokens_min) = filter.cache_read_input_tokens_min {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("cache_read_input_tokens >= ");
        qb.push_bind(cache_read_input_tokens_min);
    }
    if let Some(cache_read_input_tokens_max) = filter.cache_read_input_tokens_max {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("cache_read_input_tokens <= ");
        qb.push_bind(cache_read_input_tokens_max);
    }
    if let Some(cache_creation_input_tokens_min) = filter.cache_creation_input_tokens_min {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("cache_creation_input_tokens >= ");
        qb.push_bind(cache_creation_input_tokens_min);
    }
    if let Some(cache_creation_input_tokens_max) = filter.cache_creation_input_tokens_max {
        qb.push(if has_where { " AND " } else { " WHERE " });
        qb.push("cache_creation_input_tokens <= ");
        qb.push_bind(cache_creation_input_tokens_max);
    }
}

fn append_request_logs_joins_postgres(
    qb: &mut QueryBuilder<'_, Postgres>,
    filter: &RequestLogFilter,
) {
    if filter.api_key_log_enabled.is_some() {
        qb.push(" JOIN api_keys ak ON ak.id = request_logs.api_key_id");
    }
}

fn append_request_logs_filters_postgres(
    qb: &mut QueryBuilder<'_, Postgres>,
    filter: &RequestLogFilter,
) {
    let mut has_where = false;

    if let Some(query) = filter
        .query
        .as_ref()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        let pattern = format!("%{query}%");
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("(");
        qb.push("request_logs.id ILIKE ");
        qb.push_bind(pattern.clone());
        qb.push(" OR request_logs.model ILIKE ");
        qb.push_bind(pattern.clone());
        qb.push(" OR request_logs.error_type ILIKE ");
        qb.push_bind(pattern.clone());
        qb.push(" OR request_logs.error_message ILIKE ");
        qb.push_bind(pattern.clone());
        qb.push(" OR request_logs.transport ILIKE ");
        qb.push_bind(pattern.clone());
        qb.push(" OR request_logs.span_kind ILIKE ");
        qb.push_bind(pattern);
        qb.push(")");
    }
    if let Some(model) = filter
        .model
        .as_ref()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("model ILIKE ");
        qb.push_bind(format!("%{model}%"));
    }
    if let Some(provider_id) = filter.provider_id {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("provider_id = ");
        qb.push_bind(provider_id);
    }
    if let Some(endpoint_id) = filter.endpoint_id {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("endpoint_id = ");
        qb.push_bind(endpoint_id);
    }
    if let Some(upstream_key_id) = filter.upstream_key_id {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("upstream_key_id = ");
        qb.push_bind(upstream_key_id);
    }
    if let Some(api_key_id) = filter.api_key_id {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("api_key_id = ");
        qb.push_bind(api_key_id);
    }
    if let Some(api_key_log_enabled) = filter.api_key_log_enabled {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("ak.log_enabled = ");
        qb.push_bind(api_key_log_enabled);
    }
    if let Some(api_format) = filter
        .api_format
        .as_ref()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("api_format = ");
        qb.push_bind(api_format);
    }
    if let Some(error_type) = filter
        .error_type
        .as_ref()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("error_type ILIKE ");
        qb.push_bind(format!("%{error_type}%"));
    }
    if let Some(status_class) = filter.status_class {
        let start = (status_class as i64) * 100;
        let end = start + 100;
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("http_status >= ");
        qb.push_bind(start);
        qb.push(" AND http_status < ");
        qb.push_bind(end);
    }
    if let Some(status_filter) = filter.status_filter {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        match status_filter {
            RequestLogStatusFilter::Anomaly => {
                qb.push("(request_logs.http_status >= 400 OR (request_logs.error_type IS NOT NULL AND TRIM(request_logs.error_type) <> ''))");
            }
            RequestLogStatusFilter::StreamAnomaly2xx => {
                qb.push("(request_logs.http_status >= 200 AND request_logs.http_status < 300 AND request_logs.error_type IS NOT NULL AND TRIM(request_logs.error_type) <> '')");
            }
        }
    }
    if let Some(time_from_ms) = filter.time_from_ms {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("time_ms >= ");
        qb.push_bind(time_from_ms);
    }
    if let Some(time_to_ms) = filter.time_to_ms {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("time_ms <= ");
        qb.push_bind(time_to_ms);
    }
    if let Some(duration_ms_min) = filter.duration_ms_min {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("duration_ms >= ");
        qb.push_bind(duration_ms_min);
    }
    if let Some(duration_ms_max) = filter.duration_ms_max {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("duration_ms <= ");
        qb.push_bind(duration_ms_max);
    }
    if let Some(total_tokens_min) = filter.total_tokens_min {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("(input_tokens + output_tokens + cache_read_input_tokens + cache_creation_input_tokens) >= ");
        qb.push_bind(total_tokens_min);
    }
    if let Some(total_tokens_max) = filter.total_tokens_max {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("(input_tokens + output_tokens + cache_read_input_tokens + cache_creation_input_tokens) <= ");
        qb.push_bind(total_tokens_max);
    }
    if let Some(usage_observed) = filter.usage_observed {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("usage_observed = ");
        qb.push_bind(usage_observed);
    }
    if let Some(reasoning_output_tokens_min) = filter.reasoning_output_tokens_min {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("reasoning_output_tokens >= ");
        qb.push_bind(reasoning_output_tokens_min);
    }
    if let Some(reasoning_output_tokens_max) = filter.reasoning_output_tokens_max {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("reasoning_output_tokens <= ");
        qb.push_bind(reasoning_output_tokens_max);
    }
    if let Some(cache_read_input_tokens_min) = filter.cache_read_input_tokens_min {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("cache_read_input_tokens >= ");
        qb.push_bind(cache_read_input_tokens_min);
    }
    if let Some(cache_read_input_tokens_max) = filter.cache_read_input_tokens_max {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("cache_read_input_tokens <= ");
        qb.push_bind(cache_read_input_tokens_max);
    }
    if let Some(cache_creation_input_tokens_min) = filter.cache_creation_input_tokens_min {
        qb.push(if has_where { " AND " } else { " WHERE " });
        has_where = true;
        qb.push("cache_creation_input_tokens >= ");
        qb.push_bind(cache_creation_input_tokens_min);
    }
    if let Some(cache_creation_input_tokens_max) = filter.cache_creation_input_tokens_max {
        qb.push(if has_where { " AND " } else { " WHERE " });
        qb.push("cache_creation_input_tokens <= ");
        qb.push_bind(cache_creation_input_tokens_max);
    }
}

fn row_to_request_log_sqlite(row: sqlx::sqlite::SqliteRow) -> RequestLogRow {
    RequestLogRow {
        id: row.get::<String, _>("id"),
        time_ms: row.get::<i64, _>("time_ms"),
        api_key_id: row.get::<i64, _>("api_key_id"),
        provider_id: row.get::<Option<i64>, _>("provider_id"),
        endpoint_id: row.get::<Option<i64>, _>("endpoint_id"),
        upstream_key_id: row.get::<Option<i64>, _>("upstream_key_id"),
        api_format: row.get::<String, _>("api_format"),
        upstream_api_format: row.get::<Option<String>, _>("upstream_api_format"),
        model: row.get::<Option<String>, _>("model"),
        http_status: row.get::<Option<i32>, _>("http_status"),
        error_type: row.get::<Option<String>, _>("error_type"),
        error_message: row.get::<Option<String>, _>("error_message"),
        span_kind: row.get::<String, _>("span_kind"),
        transport: row.get::<String, _>("transport"),
        parent_id: row.get::<Option<String>, _>("parent_id"),
        ws_session_id: row.get::<Option<String>, _>("ws_session_id"),
        ttft_source: row.get::<Option<String>, _>("ttft_source"),
        requested_reasoning_effort: row.get::<Option<String>, _>("requested_reasoning_effort"),
        upstream_reasoning_effort: row.get::<Option<String>, _>("upstream_reasoning_effort"),
        requested_service_tier: row.get::<Option<String>, _>("requested_service_tier"),
        upstream_service_tier: row.get::<Option<String>, _>("upstream_service_tier"),
        service_tier: row.get::<Option<String>, _>("service_tier"),
        routing_trace: row
            .get::<Option<String>, _>("routing_trace_json")
            .and_then(|value| serde_json::from_str(&value).ok()),
        input_tokens: row.get::<i64, _>("input_tokens"),
        output_tokens: row.get::<i64, _>("output_tokens"),
        cache_read_input_tokens: row.get::<i64, _>("cache_read_input_tokens"),
        cache_creation_input_tokens: row.get::<i64, _>("cache_creation_input_tokens"),
        reasoning_output_tokens: row.get::<i64, _>("reasoning_output_tokens"),
        usage_observed: row.get::<i64, _>("usage_observed") != 0,
        price_version_id: row.get::<Option<i64>, _>("price_version_id"),
        price_tier_index: row.get::<Option<i32>, _>("price_tier_index"),
        t_stream_ms: row.get::<Option<i64>, _>("t_stream_ms"),
        t_first_byte_ms: row.get::<Option<i64>, _>("t_first_byte_ms"),
        t_first_token_ms: row.get::<Option<i64>, _>("t_first_token_ms"),
        duration_ms: row.get::<Option<i64>, _>("duration_ms"),
        created_at_ms: row.get::<i64, _>("created_at_ms"),
    }
}

fn row_to_request_log_postgres(row: sqlx::postgres::PgRow) -> RequestLogRow {
    RequestLogRow {
        id: row.get::<String, _>("id"),
        time_ms: row.get::<i64, _>("time_ms"),
        api_key_id: row.get::<i64, _>("api_key_id"),
        provider_id: row.get::<Option<i64>, _>("provider_id"),
        endpoint_id: row.get::<Option<i64>, _>("endpoint_id"),
        upstream_key_id: row.get::<Option<i64>, _>("upstream_key_id"),
        api_format: row.get::<String, _>("api_format"),
        upstream_api_format: row.get::<Option<String>, _>("upstream_api_format"),
        model: row.get::<Option<String>, _>("model"),
        http_status: row.get::<Option<i32>, _>("http_status"),
        error_type: row.get::<Option<String>, _>("error_type"),
        error_message: row.get::<Option<String>, _>("error_message"),
        span_kind: row.get::<String, _>("span_kind"),
        transport: row.get::<String, _>("transport"),
        parent_id: row.get::<Option<String>, _>("parent_id"),
        ws_session_id: row.get::<Option<String>, _>("ws_session_id"),
        ttft_source: row.get::<Option<String>, _>("ttft_source"),
        requested_reasoning_effort: row.get::<Option<String>, _>("requested_reasoning_effort"),
        upstream_reasoning_effort: row.get::<Option<String>, _>("upstream_reasoning_effort"),
        requested_service_tier: row.get::<Option<String>, _>("requested_service_tier"),
        upstream_service_tier: row.get::<Option<String>, _>("upstream_service_tier"),
        service_tier: row.get::<Option<String>, _>("service_tier"),
        routing_trace: row
            .get::<Option<String>, _>("routing_trace_json")
            .and_then(|value| serde_json::from_str(&value).ok()),
        input_tokens: row.get::<i64, _>("input_tokens"),
        output_tokens: row.get::<i64, _>("output_tokens"),
        cache_read_input_tokens: row.get::<i64, _>("cache_read_input_tokens"),
        cache_creation_input_tokens: row.get::<i64, _>("cache_creation_input_tokens"),
        reasoning_output_tokens: row.get::<i64, _>("reasoning_output_tokens"),
        usage_observed: row.get::<bool, _>("usage_observed"),
        price_version_id: row.get::<Option<i64>, _>("price_version_id"),
        price_tier_index: row.get::<Option<i32>, _>("price_tier_index"),
        t_stream_ms: row.get::<Option<i64>, _>("t_stream_ms"),
        t_first_byte_ms: row.get::<Option<i64>, _>("t_first_byte_ms"),
        t_first_token_ms: row.get::<Option<i64>, _>("t_first_token_ms"),
        duration_ms: row.get::<Option<i64>, _>("duration_ms"),
        created_at_ms: row.get::<i64, _>("created_at_ms"),
    }
}

fn row_to_model_alias_sqlite(row: sqlx::sqlite::SqliteRow) -> ModelAlias {
    ModelAlias {
        id: row.get::<i64, _>("id"),
        name: row.get::<String, _>("name"),
        enabled: row.get::<i64, _>("enabled") != 0,
        mode: row.get::<String, _>("mode"),
        created_at_ms: row.get::<i64, _>("created_at_ms"),
        updated_at_ms: row.get::<i64, _>("updated_at_ms"),
    }
}

fn row_to_model_alias_postgres(row: sqlx::postgres::PgRow) -> ModelAlias {
    ModelAlias {
        id: row.get::<i64, _>("id"),
        name: row.get::<String, _>("name"),
        enabled: row.get::<bool, _>("enabled"),
        mode: row.get::<String, _>("mode"),
        created_at_ms: row.get::<i64, _>("created_at_ms"),
        updated_at_ms: row.get::<i64, _>("updated_at_ms"),
    }
}

async fn list_model_aliases_sqlite(pool: &SqlitePool) -> Result<Vec<ModelAlias>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT id, name, enabled, mode, created_at_ms, updated_at_ms
FROM model_aliases
ORDER BY name ASC, id ASC
"#,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(row_to_model_alias_sqlite).collect())
}

async fn list_model_aliases_postgres(pool: &PgPool) -> Result<Vec<ModelAlias>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT id, name, enabled, mode, created_at_ms, updated_at_ms
FROM model_aliases
ORDER BY name ASC, id ASC
"#,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(row_to_model_alias_postgres).collect())
}

fn row_to_model_alias_target_sqlite(row: sqlx::sqlite::SqliteRow) -> ModelAliasTarget {
    ModelAliasTarget {
        id: row.get::<i64, _>("id"),
        alias_id: row.get::<i64, _>("alias_id"),
        provider_id: row.get::<i64, _>("provider_id"),
        upstream_model: row.get::<String, _>("upstream_model"),
        enabled: row.get::<i64, _>("enabled") != 0,
        priority: row.get::<i64, _>("priority") as i32,
        weight: row.get::<i64, _>("weight") as i32,
        created_at_ms: row.get::<i64, _>("created_at_ms"),
        updated_at_ms: row.get::<i64, _>("updated_at_ms"),
    }
}

fn row_to_model_alias_target_postgres(row: sqlx::postgres::PgRow) -> ModelAliasTarget {
    ModelAliasTarget {
        id: row.get::<i64, _>("id"),
        alias_id: row.get::<i64, _>("alias_id"),
        provider_id: row.get::<i64, _>("provider_id"),
        upstream_model: row.get::<String, _>("upstream_model"),
        enabled: row.get::<bool, _>("enabled"),
        priority: row.get::<i32, _>("priority"),
        weight: row.get::<i32, _>("weight"),
        created_at_ms: row.get::<i64, _>("created_at_ms"),
        updated_at_ms: row.get::<i64, _>("updated_at_ms"),
    }
}

async fn list_model_alias_targets_sqlite(
    pool: &SqlitePool,
    alias_id: Option<i64>,
) -> Result<Vec<ModelAliasTarget>, DbError> {
    let rows = if let Some(alias_id) = alias_id {
        sqlx::query(
            r#"
SELECT id, alias_id, provider_id, upstream_model, enabled, priority, weight, created_at_ms, updated_at_ms
FROM model_alias_targets
WHERE alias_id = ?
ORDER BY priority ASC, id ASC
"#,
        )
        .bind(alias_id)
        .fetch_all(pool)
        .await?
    } else {
        sqlx::query(
            r#"
SELECT id, alias_id, provider_id, upstream_model, enabled, priority, weight, created_at_ms, updated_at_ms
FROM model_alias_targets
ORDER BY alias_id ASC, priority ASC, id ASC
"#,
        )
        .fetch_all(pool)
        .await?
    };
    Ok(rows
        .into_iter()
        .map(row_to_model_alias_target_sqlite)
        .collect())
}

async fn list_model_alias_targets_postgres(
    pool: &PgPool,
    alias_id: Option<i64>,
) -> Result<Vec<ModelAliasTarget>, DbError> {
    let rows = if let Some(alias_id) = alias_id {
        sqlx::query(
            r#"
SELECT id, alias_id, provider_id, upstream_model, enabled, priority, weight, created_at_ms, updated_at_ms
FROM model_alias_targets
WHERE alias_id = $1
ORDER BY priority ASC, id ASC
"#,
        )
        .bind(alias_id)
        .fetch_all(pool)
        .await?
    } else {
        sqlx::query(
            r#"
SELECT id, alias_id, provider_id, upstream_model, enabled, priority, weight, created_at_ms, updated_at_ms
FROM model_alias_targets
ORDER BY alias_id ASC, priority ASC, id ASC
"#,
        )
        .fetch_all(pool)
        .await?
    };
    Ok(rows
        .into_iter()
        .map(row_to_model_alias_target_postgres)
        .collect())
}

async fn upsert_stats_hourly_sqlite(
    pool: &SqlitePool,
    rows: &[StatsHourlyRow],
) -> Result<(), DbError> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    for r in rows {
        sqlx::query(STATS_HOURLY_UPSERT_SQLITE)
            .bind(r.bucket_ms)
            .bind(r.api_key_id)
            .bind(r.provider_id)
            .bind(r.endpoint_id)
            .bind(r.upstream_key_id)
            .bind(&r.api_format)
            .bind(&r.model)
            .bind(r.price_version_id)
            .bind(r.price_tier_index)
            .bind(r.request_success)
            .bind(r.request_failed)
            .bind(r.input_tokens)
            .bind(r.output_tokens)
            .bind(r.cache_read_input_tokens)
            .bind(r.cache_creation_input_tokens)
            .bind(r.reasoning_output_tokens)
            .bind(r.usage_observed_requests)
            .bind(r.wait_time_ms)
            .bind(r.latency_lt_500ms)
            .bind(r.latency_lt_1000ms)
            .bind(r.latency_lt_2000ms)
            .bind(r.latency_lt_5000ms)
            .bind(r.latency_lt_15000ms)
            .bind(r.latency_gte_15000ms)
            .bind(r.updated_at_ms)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn upsert_stats_hourly_postgres(
    pool: &PgPool,
    rows: &[StatsHourlyRow],
) -> Result<(), DbError> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    for r in rows {
        sqlx::query(STATS_HOURLY_UPSERT_POSTGRES)
            .bind(r.bucket_ms)
            .bind(r.api_key_id)
            .bind(r.provider_id)
            .bind(r.endpoint_id)
            .bind(r.upstream_key_id)
            .bind(&r.api_format)
            .bind(&r.model)
            .bind(r.price_version_id)
            .bind(r.price_tier_index)
            .bind(r.request_success)
            .bind(r.request_failed)
            .bind(r.input_tokens)
            .bind(r.output_tokens)
            .bind(r.cache_read_input_tokens)
            .bind(r.cache_creation_input_tokens)
            .bind(r.reasoning_output_tokens)
            .bind(r.usage_observed_requests)
            .bind(r.wait_time_ms)
            .bind(r.latency_lt_500ms)
            .bind(r.latency_lt_1000ms)
            .bind(r.latency_lt_2000ms)
            .bind(r.latency_lt_5000ms)
            .bind(r.latency_lt_15000ms)
            .bind(r.latency_gte_15000ms)
            .bind(r.updated_at_ms)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

const STATS_HOURLY_UPSERT_SQLITE: &str = r#"
INSERT INTO stats_hourly (
  bucket_ms, api_key_id, provider_id, endpoint_id, upstream_key_id, api_format, model,
  price_version_id, price_tier_index,
  request_success, request_failed,
  input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
  reasoning_output_tokens, usage_observed_requests,
  wait_time_ms,
  latency_lt_500ms, latency_lt_1000ms, latency_lt_2000ms, latency_lt_5000ms,
  latency_lt_15000ms, latency_gte_15000ms, updated_at_ms
) VALUES (
  ?, ?, ?, ?, ?, ?, ?,
  ?, ?,
  ?, ?,
  ?, ?, ?, ?,
  ?, ?,
  ?,
  ?, ?, ?, ?,
  ?, ?, ?
)
ON CONFLICT(bucket_ms, api_key_id, provider_id, endpoint_id, upstream_key_id, api_format, model, price_version_id, price_tier_index)
DO UPDATE SET
  request_success = stats_hourly.request_success + excluded.request_success,
  request_failed = stats_hourly.request_failed + excluded.request_failed,
  input_tokens = stats_hourly.input_tokens + excluded.input_tokens,
  output_tokens = stats_hourly.output_tokens + excluded.output_tokens,
  cache_read_input_tokens = stats_hourly.cache_read_input_tokens + excluded.cache_read_input_tokens,
  cache_creation_input_tokens = stats_hourly.cache_creation_input_tokens + excluded.cache_creation_input_tokens,
  reasoning_output_tokens = stats_hourly.reasoning_output_tokens + excluded.reasoning_output_tokens,
  usage_observed_requests = stats_hourly.usage_observed_requests + excluded.usage_observed_requests,
  wait_time_ms = stats_hourly.wait_time_ms + excluded.wait_time_ms,
  latency_lt_500ms = stats_hourly.latency_lt_500ms + excluded.latency_lt_500ms,
  latency_lt_1000ms = stats_hourly.latency_lt_1000ms + excluded.latency_lt_1000ms,
  latency_lt_2000ms = stats_hourly.latency_lt_2000ms + excluded.latency_lt_2000ms,
  latency_lt_5000ms = stats_hourly.latency_lt_5000ms + excluded.latency_lt_5000ms,
  latency_lt_15000ms = stats_hourly.latency_lt_15000ms + excluded.latency_lt_15000ms,
  latency_gte_15000ms = stats_hourly.latency_gte_15000ms + excluded.latency_gte_15000ms,
  updated_at_ms = excluded.updated_at_ms
"#;

const STATS_HOURLY_UPSERT_POSTGRES: &str = r#"
INSERT INTO stats_hourly (
  bucket_ms, api_key_id, provider_id, endpoint_id, upstream_key_id, api_format, model,
  price_version_id, price_tier_index,
  request_success, request_failed,
  input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
  reasoning_output_tokens, usage_observed_requests,
  wait_time_ms,
  latency_lt_500ms, latency_lt_1000ms, latency_lt_2000ms, latency_lt_5000ms,
  latency_lt_15000ms, latency_gte_15000ms, updated_at_ms
) VALUES (
  $1, $2, $3, $4, $5, $6, $7,
  $8, $9,
  $10, $11,
  $12, $13, $14, $15,
  $16, $17,
  $18,
  $19, $20, $21, $22,
  $23, $24, $25
)
ON CONFLICT(bucket_ms, api_key_id, provider_id, endpoint_id, upstream_key_id, api_format, model, price_version_id, price_tier_index)
DO UPDATE SET
  request_success = stats_hourly.request_success + EXCLUDED.request_success,
  request_failed = stats_hourly.request_failed + EXCLUDED.request_failed,
  input_tokens = stats_hourly.input_tokens + EXCLUDED.input_tokens,
  output_tokens = stats_hourly.output_tokens + EXCLUDED.output_tokens,
  cache_read_input_tokens = stats_hourly.cache_read_input_tokens + EXCLUDED.cache_read_input_tokens,
  cache_creation_input_tokens = stats_hourly.cache_creation_input_tokens + EXCLUDED.cache_creation_input_tokens,
  reasoning_output_tokens = stats_hourly.reasoning_output_tokens + EXCLUDED.reasoning_output_tokens,
  usage_observed_requests = stats_hourly.usage_observed_requests + EXCLUDED.usage_observed_requests,
  wait_time_ms = stats_hourly.wait_time_ms + EXCLUDED.wait_time_ms,
  latency_lt_500ms = stats_hourly.latency_lt_500ms + EXCLUDED.latency_lt_500ms,
  latency_lt_1000ms = stats_hourly.latency_lt_1000ms + EXCLUDED.latency_lt_1000ms,
  latency_lt_2000ms = stats_hourly.latency_lt_2000ms + EXCLUDED.latency_lt_2000ms,
  latency_lt_5000ms = stats_hourly.latency_lt_5000ms + EXCLUDED.latency_lt_5000ms,
  latency_lt_15000ms = stats_hourly.latency_lt_15000ms + EXCLUDED.latency_lt_15000ms,
  latency_gte_15000ms = stats_hourly.latency_gte_15000ms + EXCLUDED.latency_gte_15000ms,
  updated_at_ms = EXCLUDED.updated_at_ms
"#;

async fn list_runtime_settings_sqlite(
    pool: &SqlitePool,
) -> Result<Vec<RuntimeSettingRow>, DbError> {
    let rows =
        sqlx::query("SELECT key, value_json, updated_at_ms FROM runtime_settings ORDER BY key ASC")
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .map(|row| RuntimeSettingRow {
            key: row.get::<String, _>("key"),
            value_json: row.get::<String, _>("value_json"),
            updated_at_ms: row.get::<i64, _>("updated_at_ms"),
        })
        .collect())
}

async fn list_runtime_settings_postgres(pool: &PgPool) -> Result<Vec<RuntimeSettingRow>, DbError> {
    let rows =
        sqlx::query("SELECT key, value_json, updated_at_ms FROM runtime_settings ORDER BY key ASC")
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .map(|row| RuntimeSettingRow {
            key: row.get::<String, _>("key"),
            value_json: row.get::<String, _>("value_json"),
            updated_at_ms: row.get::<i64, _>("updated_at_ms"),
        })
        .collect())
}

async fn migrate_sqlite(pool: &SqlitePool) -> Result<(), DbError> {
    // Core tables
    sqlx::query(
        r#"
CREATE TABLE IF NOT EXISTS api_keys (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  key_hash TEXT NOT NULL UNIQUE,
  name TEXT NOT NULL,
  enabled INTEGER NOT NULL,
  expires_at_ms INTEGER,
  log_enabled INTEGER NOT NULL,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL
);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        r#"
CREATE TABLE IF NOT EXISTS upstream_providers (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  name TEXT NOT NULL,
  provider_type TEXT NOT NULL,
  enabled INTEGER NOT NULL,
  priority INTEGER NOT NULL,
  weight INTEGER NOT NULL,
  supports_include_usage INTEGER NOT NULL,
  websocket_enabled INTEGER NOT NULL DEFAULT 0,
  beta_features TEXT NOT NULL DEFAULT '[]',
  request_overrides_json TEXT NOT NULL DEFAULT '{"headers":[],"body":[]}',
  key_selection_strategy TEXT NOT NULL DEFAULT 'round_robin',
  max_attempts INTEGER NOT NULL DEFAULT 2,
  max_concurrency INTEGER,
  circuit_breaker_enabled INTEGER NOT NULL DEFAULT 1,
  circuit_breaker_failure_threshold INTEGER NOT NULL DEFAULT 3,
  circuit_breaker_open_ms INTEGER NOT NULL DEFAULT 30000,
  circuit_breaker_half_open_success_threshold INTEGER NOT NULL DEFAULT 2,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL
);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        r#"
CREATE TABLE IF NOT EXISTS provider_groups (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  name TEXT NOT NULL,
  normalized_name TEXT NOT NULL UNIQUE,
  is_default INTEGER NOT NULL DEFAULT 0,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS provider_group_providers (
  group_id INTEGER NOT NULL,
  provider_id INTEGER NOT NULL,
  priority_override INTEGER,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  PRIMARY KEY(group_id, provider_id),
  FOREIGN KEY(group_id) REFERENCES provider_groups(id) ON DELETE CASCADE,
  FOREIGN KEY(provider_id) REFERENCES upstream_providers(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_provider_group_providers_provider ON provider_group_providers(provider_id);
CREATE TABLE IF NOT EXISTS provider_group_api_keys (
  group_id INTEGER NOT NULL,
  api_key_id INTEGER NOT NULL,
  created_at_ms INTEGER NOT NULL,
  PRIMARY KEY(group_id, api_key_id),
  FOREIGN KEY(group_id) REFERENCES provider_groups(id) ON DELETE CASCADE,
  FOREIGN KEY(api_key_id) REFERENCES api_keys(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_provider_group_api_keys_api_key ON provider_group_api_keys(api_key_id);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        r#"
CREATE TABLE IF NOT EXISTS upstream_endpoints (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  provider_id INTEGER NOT NULL,
  name TEXT NOT NULL,
  base_url TEXT NOT NULL,
  enabled INTEGER NOT NULL,
  priority INTEGER NOT NULL,
  weight INTEGER NOT NULL,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  FOREIGN KEY(provider_id) REFERENCES upstream_providers(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_upstream_endpoints_provider ON upstream_endpoints(provider_id);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        r#"
CREATE TABLE IF NOT EXISTS upstream_keys (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  provider_id INTEGER NOT NULL,
  name TEXT NOT NULL,
  secret_enc TEXT NOT NULL,
  enabled INTEGER NOT NULL,
  priority INTEGER NOT NULL,
  weight INTEGER NOT NULL,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  FOREIGN KEY(provider_id) REFERENCES upstream_providers(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_upstream_keys_provider ON upstream_keys(provider_id);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        r#"
CREATE TABLE IF NOT EXISTS provider_models (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  provider_id INTEGER NOT NULL,
  upstream_model TEXT NOT NULL,
  alias TEXT,
  enabled INTEGER NOT NULL,
  available INTEGER NOT NULL DEFAULT 1,
  responses_via_chat_enabled INTEGER NOT NULL DEFAULT 0,
  messages_via_chat_enabled INTEGER NOT NULL DEFAULT 0,
  messages_via_responses_enabled INTEGER NOT NULL DEFAULT 0,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  FOREIGN KEY(provider_id) REFERENCES upstream_providers(id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_provider_models_provider_model ON provider_models(provider_id, upstream_model);
CREATE UNIQUE INDEX IF NOT EXISTS idx_provider_models_alias_unique
  ON provider_models(alias)
  WHERE alias IS NOT NULL AND alias <> '';
"#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        r#"
CREATE TABLE IF NOT EXISTS upstream_key_models (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  upstream_key_id INTEGER NOT NULL,
  model_name TEXT NOT NULL,
  enabled INTEGER NOT NULL,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  FOREIGN KEY(upstream_key_id) REFERENCES upstream_keys(id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_upstream_key_models_key_model ON upstream_key_models(upstream_key_id, model_name);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        r#"
CREATE TABLE IF NOT EXISTS gateway_model_policies (
  model_name TEXT PRIMARY KEY,
  enabled INTEGER NOT NULL,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL
);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        r#"
CREATE TABLE IF NOT EXISTS model_routes (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  model_name TEXT NOT NULL UNIQUE,
  enabled INTEGER NOT NULL,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS model_route_providers (
  route_id INTEGER NOT NULL,
  provider_id INTEGER NOT NULL,
  PRIMARY KEY(route_id, provider_id),
  FOREIGN KEY(route_id) REFERENCES model_routes(id) ON DELETE CASCADE,
  FOREIGN KEY(provider_id) REFERENCES upstream_providers(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_model_route_providers_route ON model_route_providers(route_id);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        r#"
CREATE TABLE IF NOT EXISTS model_aliases (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  name TEXT NOT NULL UNIQUE,
  enabled INTEGER NOT NULL,
  mode TEXT NOT NULL,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS model_alias_targets (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  alias_id INTEGER NOT NULL,
  provider_id INTEGER NOT NULL,
  upstream_model TEXT NOT NULL,
  enabled INTEGER NOT NULL,
  priority INTEGER NOT NULL,
  weight INTEGER NOT NULL,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  FOREIGN KEY(alias_id) REFERENCES model_aliases(id) ON DELETE CASCADE,
  FOREIGN KEY(provider_id) REFERENCES upstream_providers(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_model_alias_targets_alias ON model_alias_targets(alias_id, priority ASC, id ASC);
CREATE INDEX IF NOT EXISTS idx_model_alias_targets_provider ON model_alias_targets(provider_id);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        r#"
CREATE TABLE IF NOT EXISTS model_prices (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  provider_id INTEGER,
  model_name TEXT NOT NULL,
  price_data_json TEXT NOT NULL,
  active INTEGER NOT NULL DEFAULT 1,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_model_prices_model_created ON model_prices(model_name, created_at_ms DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_model_prices_provider_model_created ON model_prices(provider_id, model_name, created_at_ms DESC, id DESC);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        r#"
CREATE TABLE IF NOT EXISTS stats_daily (
  date TEXT NOT NULL,
  api_key_id INTEGER NOT NULL,
  request_success INTEGER NOT NULL,
  request_failed INTEGER NOT NULL,
  input_tokens INTEGER NOT NULL,
  output_tokens INTEGER NOT NULL,
  cache_read_input_tokens INTEGER NOT NULL,
  cache_creation_input_tokens INTEGER NOT NULL,
  reasoning_output_tokens INTEGER NOT NULL DEFAULT 0,
  usage_observed_requests INTEGER NOT NULL DEFAULT 0,
  wait_time_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  PRIMARY KEY(date, api_key_id)
);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        r#"
CREATE TABLE IF NOT EXISTS stats_hourly (
  bucket_ms INTEGER NOT NULL,
  api_key_id INTEGER NOT NULL,
  provider_id INTEGER NOT NULL,
  endpoint_id INTEGER NOT NULL,
  upstream_key_id INTEGER NOT NULL,
  api_format TEXT NOT NULL,
  model TEXT NOT NULL,
  price_version_id INTEGER NOT NULL DEFAULT 0,
  price_tier_index INTEGER NOT NULL DEFAULT -1,
  request_success INTEGER NOT NULL,
  request_failed INTEGER NOT NULL,
  input_tokens INTEGER NOT NULL,
  output_tokens INTEGER NOT NULL,
  cache_read_input_tokens INTEGER NOT NULL,
  cache_creation_input_tokens INTEGER NOT NULL,
  reasoning_output_tokens INTEGER NOT NULL,
  usage_observed_requests INTEGER NOT NULL,
  wait_time_ms INTEGER NOT NULL,
  latency_lt_500ms INTEGER NOT NULL,
  latency_lt_1000ms INTEGER NOT NULL,
  latency_lt_2000ms INTEGER NOT NULL,
  latency_lt_5000ms INTEGER NOT NULL,
  latency_lt_15000ms INTEGER NOT NULL,
  latency_gte_15000ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  PRIMARY KEY(bucket_ms, api_key_id, provider_id, endpoint_id, upstream_key_id, api_format, model, price_version_id, price_tier_index)
);
CREATE INDEX IF NOT EXISTS idx_stats_hourly_bucket ON stats_hourly(bucket_ms);
CREATE INDEX IF NOT EXISTS idx_stats_hourly_model_bucket ON stats_hourly(model, bucket_ms);
CREATE INDEX IF NOT EXISTS idx_stats_hourly_provider_bucket ON stats_hourly(provider_id, bucket_ms);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        r#"
CREATE TABLE IF NOT EXISTS runtime_settings (
  key TEXT PRIMARY KEY,
  value_json TEXT NOT NULL,
  updated_at_ms INTEGER NOT NULL
);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        r#"
CREATE TABLE IF NOT EXISTS console_preferences (
  key TEXT PRIMARY KEY,
  value_json TEXT NOT NULL,
  updated_at_ms INTEGER NOT NULL
);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        r#"
CREATE TABLE IF NOT EXISTS request_logs (
  id TEXT PRIMARY KEY,
  time_ms INTEGER NOT NULL,
  api_key_id INTEGER NOT NULL,
  provider_id INTEGER,
  endpoint_id INTEGER,
  upstream_key_id INTEGER,
  api_format TEXT NOT NULL,
  upstream_api_format TEXT,
  model TEXT,
  http_status INTEGER,
  error_type TEXT,
  error_message TEXT,
  input_tokens INTEGER NOT NULL,
  output_tokens INTEGER NOT NULL,
  cache_read_input_tokens INTEGER NOT NULL,
  cache_creation_input_tokens INTEGER NOT NULL,
  reasoning_output_tokens INTEGER NOT NULL DEFAULT 0,
  usage_observed INTEGER NOT NULL DEFAULT 0,
  price_version_id INTEGER,
  price_tier_index INTEGER,
  t_stream_ms INTEGER,
  t_first_byte_ms INTEGER,
  t_first_token_ms INTEGER,
  duration_ms INTEGER,
  span_kind TEXT NOT NULL DEFAULT 'request',
  transport TEXT NOT NULL DEFAULT 'http',
  parent_id TEXT,
  ws_session_id TEXT,
  routing_trace_json TEXT,
  created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_request_logs_time ON request_logs(time_ms DESC);
CREATE INDEX IF NOT EXISTS idx_request_logs_api_key_time ON request_logs(api_key_id, time_ms DESC);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        r#"
CREATE TABLE IF NOT EXISTS stats_events (
  id TEXT PRIMARY KEY,
  time_ms INTEGER NOT NULL,
  api_key_id INTEGER NOT NULL,
  provider_id INTEGER,
  endpoint_id INTEGER,
  upstream_key_id INTEGER,
  api_format TEXT NOT NULL,
  model TEXT,
  http_status INTEGER,
  error_type TEXT,
  input_tokens INTEGER NOT NULL,
  output_tokens INTEGER NOT NULL,
  cache_read_input_tokens INTEGER NOT NULL,
  cache_creation_input_tokens INTEGER NOT NULL,
  reasoning_output_tokens INTEGER NOT NULL DEFAULT 0,
  usage_observed INTEGER NOT NULL DEFAULT 0,
  price_version_id INTEGER,
  price_tier_index INTEGER,
  duration_ms INTEGER,
  created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_stats_events_time ON stats_events(time_ms DESC);
"#,
    )
    .execute(pool)
    .await?;

    ensure_sqlite_token_usage_columns(pool).await?;
    ensure_sqlite_upstream_providers_websocket_enabled(pool).await?;
    ensure_sqlite_upstream_providers_beta_features(pool).await?;
    ensure_sqlite_upstream_providers_request_overrides(pool).await?;
    ensure_sqlite_upstream_providers_key_selection_strategy(pool).await?;
    ensure_sqlite_upstream_providers_resilience(pool).await?;
    ensure_sqlite_default_provider_group(pool).await?;
    ensure_sqlite_request_log_span_columns(pool).await?;
    ensure_sqlite_responses_via_chat_columns(pool).await?;
    crate::codex_oauth::migrate_sqlite(pool).await?;
    ensure_sqlite_model_prices_provider_scope(pool).await?;
    migrate_sqlite_provider_model_aliases(pool).await?;
    migrate_sqlite_pricing_storage(pool).await?;
    ensure_sqlite_model_prices_active(pool).await?;
    ensure_sqlite_responses_via_chat_columns(pool).await?;
    crate::notification::migrate_sqlite(pool).await?;
    if !sqlite_column_exists(pool, "request_logs", "ttft_source").await? {
        sqlx::query("ALTER TABLE request_logs ADD COLUMN ttft_source TEXT")
            .execute(pool)
            .await?;
    }
    if !sqlite_column_exists(pool, "request_logs", "requested_reasoning_effort").await? {
        sqlx::query("ALTER TABLE request_logs ADD COLUMN requested_reasoning_effort TEXT")
            .execute(pool)
            .await?;
    }
    if !sqlite_column_exists(pool, "request_logs", "upstream_reasoning_effort").await? {
        sqlx::query("ALTER TABLE request_logs ADD COLUMN upstream_reasoning_effort TEXT")
            .execute(pool)
            .await?;
    }
    if !sqlite_column_exists(pool, "request_logs", "requested_service_tier").await? {
        sqlx::query("ALTER TABLE request_logs ADD COLUMN requested_service_tier TEXT")
            .execute(pool)
            .await?;
    }
    if !sqlite_column_exists(pool, "request_logs", "upstream_service_tier").await? {
        sqlx::query("ALTER TABLE request_logs ADD COLUMN upstream_service_tier TEXT")
            .execute(pool)
            .await?;
    }
    if !sqlite_column_exists(pool, "request_logs", "service_tier").await? {
        sqlx::query("ALTER TABLE request_logs ADD COLUMN service_tier TEXT")
            .execute(pool)
            .await?;
    }
    ensure_sqlite_query_indexes(pool).await?;

    Ok(())
}

async fn migrate_postgres(pool: &PgPool) -> Result<(), DbError> {
    sqlx::raw_sql(
        r#"
CREATE TABLE IF NOT EXISTS api_keys (
  id BIGSERIAL PRIMARY KEY,
  key_hash TEXT NOT NULL UNIQUE,
  name TEXT NOT NULL,
  enabled BOOLEAN NOT NULL,
  expires_at_ms BIGINT,
  log_enabled BOOLEAN NOT NULL,
  created_at_ms BIGINT NOT NULL,
  updated_at_ms BIGINT NOT NULL
);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::raw_sql(
        r#"
CREATE TABLE IF NOT EXISTS upstream_providers (
  id BIGSERIAL PRIMARY KEY,
  name TEXT NOT NULL,
  provider_type TEXT NOT NULL,
  enabled BOOLEAN NOT NULL,
  priority INTEGER NOT NULL,
  weight INTEGER NOT NULL,
  supports_include_usage BOOLEAN NOT NULL,
  websocket_enabled BOOLEAN NOT NULL DEFAULT FALSE,
  beta_features TEXT NOT NULL DEFAULT '[]',
  request_overrides_json TEXT NOT NULL DEFAULT '{"headers":[],"body":[]}',
  key_selection_strategy TEXT NOT NULL DEFAULT 'round_robin',
  max_attempts INTEGER NOT NULL DEFAULT 2,
  max_concurrency INTEGER,
  circuit_breaker_enabled BOOLEAN NOT NULL DEFAULT TRUE,
  circuit_breaker_failure_threshold INTEGER NOT NULL DEFAULT 3,
  circuit_breaker_open_ms BIGINT NOT NULL DEFAULT 30000,
  circuit_breaker_half_open_success_threshold INTEGER NOT NULL DEFAULT 2,
  created_at_ms BIGINT NOT NULL,
  updated_at_ms BIGINT NOT NULL
);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::raw_sql(
        r#"
CREATE TABLE IF NOT EXISTS provider_groups (
  id BIGSERIAL PRIMARY KEY,
  name TEXT NOT NULL,
  normalized_name TEXT NOT NULL UNIQUE,
  is_default BOOLEAN NOT NULL DEFAULT FALSE,
  created_at_ms BIGINT NOT NULL,
  updated_at_ms BIGINT NOT NULL
);
CREATE TABLE IF NOT EXISTS provider_group_providers (
  group_id BIGINT NOT NULL REFERENCES provider_groups(id) ON DELETE CASCADE,
  provider_id BIGINT NOT NULL REFERENCES upstream_providers(id) ON DELETE CASCADE,
  priority_override INTEGER,
  created_at_ms BIGINT NOT NULL,
  updated_at_ms BIGINT NOT NULL,
  PRIMARY KEY(group_id, provider_id)
);
CREATE INDEX IF NOT EXISTS idx_provider_group_providers_provider ON provider_group_providers(provider_id);
CREATE TABLE IF NOT EXISTS provider_group_api_keys (
  group_id BIGINT NOT NULL REFERENCES provider_groups(id) ON DELETE CASCADE,
  api_key_id BIGINT NOT NULL REFERENCES api_keys(id) ON DELETE CASCADE,
  created_at_ms BIGINT NOT NULL,
  PRIMARY KEY(group_id, api_key_id)
);
CREATE INDEX IF NOT EXISTS idx_provider_group_api_keys_api_key ON provider_group_api_keys(api_key_id);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::raw_sql(
        r#"
CREATE TABLE IF NOT EXISTS upstream_endpoints (
  id BIGSERIAL PRIMARY KEY,
  provider_id BIGINT NOT NULL REFERENCES upstream_providers(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  base_url TEXT NOT NULL,
  enabled BOOLEAN NOT NULL,
  priority INTEGER NOT NULL,
  weight INTEGER NOT NULL,
  created_at_ms BIGINT NOT NULL,
  updated_at_ms BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_upstream_endpoints_provider ON upstream_endpoints(provider_id);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::raw_sql(
        r#"
CREATE TABLE IF NOT EXISTS upstream_keys (
  id BIGSERIAL PRIMARY KEY,
  provider_id BIGINT NOT NULL REFERENCES upstream_providers(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  secret_enc TEXT NOT NULL,
  enabled BOOLEAN NOT NULL,
  priority INTEGER NOT NULL,
  weight INTEGER NOT NULL,
  created_at_ms BIGINT NOT NULL,
  updated_at_ms BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_upstream_keys_provider ON upstream_keys(provider_id);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::raw_sql(
        r#"
CREATE TABLE IF NOT EXISTS provider_models (
  id BIGSERIAL PRIMARY KEY,
  provider_id BIGINT NOT NULL REFERENCES upstream_providers(id) ON DELETE CASCADE,
  upstream_model TEXT NOT NULL,
  alias TEXT,
  enabled BOOLEAN NOT NULL,
  available BOOLEAN NOT NULL DEFAULT TRUE,
  responses_via_chat_enabled BOOLEAN NOT NULL DEFAULT FALSE,
  messages_via_chat_enabled BOOLEAN NOT NULL DEFAULT FALSE,
  messages_via_responses_enabled BOOLEAN NOT NULL DEFAULT FALSE,
  created_at_ms BIGINT NOT NULL,
  updated_at_ms BIGINT NOT NULL,
  UNIQUE(provider_id, upstream_model)
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_provider_models_alias_unique
  ON provider_models(alias)
  WHERE alias IS NOT NULL AND alias <> '';
"#,
    )
    .execute(pool)
    .await?;

    sqlx::raw_sql(
        r#"
CREATE TABLE IF NOT EXISTS upstream_key_models (
  id BIGSERIAL PRIMARY KEY,
  upstream_key_id BIGINT NOT NULL REFERENCES upstream_keys(id) ON DELETE CASCADE,
  model_name TEXT NOT NULL,
  enabled BOOLEAN NOT NULL,
  created_at_ms BIGINT NOT NULL,
  updated_at_ms BIGINT NOT NULL,
  UNIQUE(upstream_key_id, model_name)
);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::raw_sql(
        r#"
CREATE TABLE IF NOT EXISTS gateway_model_policies (
  model_name TEXT PRIMARY KEY,
  enabled BOOLEAN NOT NULL,
  created_at_ms BIGINT NOT NULL,
  updated_at_ms BIGINT NOT NULL
);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::raw_sql(
        r#"
CREATE TABLE IF NOT EXISTS model_routes (
  id BIGSERIAL PRIMARY KEY,
  model_name TEXT NOT NULL UNIQUE,
  enabled BOOLEAN NOT NULL,
  created_at_ms BIGINT NOT NULL,
  updated_at_ms BIGINT NOT NULL
);
CREATE TABLE IF NOT EXISTS model_route_providers (
  route_id BIGINT NOT NULL REFERENCES model_routes(id) ON DELETE CASCADE,
  provider_id BIGINT NOT NULL REFERENCES upstream_providers(id) ON DELETE CASCADE,
  PRIMARY KEY(route_id, provider_id)
);
CREATE INDEX IF NOT EXISTS idx_model_route_providers_route ON model_route_providers(route_id);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::raw_sql(
        r#"
CREATE TABLE IF NOT EXISTS model_aliases (
  id BIGSERIAL PRIMARY KEY,
  name TEXT NOT NULL UNIQUE,
  enabled BOOLEAN NOT NULL,
  mode TEXT NOT NULL,
  created_at_ms BIGINT NOT NULL,
  updated_at_ms BIGINT NOT NULL
);
CREATE TABLE IF NOT EXISTS model_alias_targets (
  id BIGSERIAL PRIMARY KEY,
  alias_id BIGINT NOT NULL REFERENCES model_aliases(id) ON DELETE CASCADE,
  provider_id BIGINT NOT NULL REFERENCES upstream_providers(id) ON DELETE CASCADE,
  upstream_model TEXT NOT NULL,
  enabled BOOLEAN NOT NULL,
  priority INTEGER NOT NULL,
  weight INTEGER NOT NULL,
  created_at_ms BIGINT NOT NULL,
  updated_at_ms BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_model_alias_targets_alias ON model_alias_targets(alias_id, priority ASC, id ASC);
CREATE INDEX IF NOT EXISTS idx_model_alias_targets_provider ON model_alias_targets(provider_id);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::raw_sql(
        r#"
CREATE TABLE IF NOT EXISTS model_prices (
  id BIGSERIAL PRIMARY KEY,
  provider_id BIGINT,
  model_name TEXT NOT NULL,
  price_data_json TEXT NOT NULL,
  active BOOLEAN NOT NULL DEFAULT TRUE,
  created_at_ms BIGINT NOT NULL,
  updated_at_ms BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_model_prices_model_created ON model_prices(model_name, created_at_ms DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_model_prices_provider_model_created ON model_prices(provider_id, model_name, created_at_ms DESC, id DESC);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::raw_sql(
        r#"
CREATE TABLE IF NOT EXISTS stats_daily (
  date TEXT NOT NULL,
  api_key_id BIGINT NOT NULL,
  request_success BIGINT NOT NULL,
  request_failed BIGINT NOT NULL,
  input_tokens BIGINT NOT NULL,
  output_tokens BIGINT NOT NULL,
  cache_read_input_tokens BIGINT NOT NULL,
  cache_creation_input_tokens BIGINT NOT NULL,
  reasoning_output_tokens BIGINT NOT NULL DEFAULT 0,
  usage_observed_requests BIGINT NOT NULL DEFAULT 0,
  wait_time_ms BIGINT NOT NULL,
  updated_at_ms BIGINT NOT NULL,
  PRIMARY KEY(date, api_key_id)
);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::raw_sql(
        r#"
CREATE TABLE IF NOT EXISTS stats_hourly (
  bucket_ms BIGINT NOT NULL,
  api_key_id BIGINT NOT NULL,
  provider_id BIGINT NOT NULL,
  endpoint_id BIGINT NOT NULL,
  upstream_key_id BIGINT NOT NULL,
  api_format TEXT NOT NULL,
  model TEXT NOT NULL,
  price_version_id BIGINT NOT NULL DEFAULT 0,
  price_tier_index INTEGER NOT NULL DEFAULT -1,
  request_success BIGINT NOT NULL,
  request_failed BIGINT NOT NULL,
  input_tokens BIGINT NOT NULL,
  output_tokens BIGINT NOT NULL,
  cache_read_input_tokens BIGINT NOT NULL,
  cache_creation_input_tokens BIGINT NOT NULL,
  reasoning_output_tokens BIGINT NOT NULL,
  usage_observed_requests BIGINT NOT NULL,
  wait_time_ms BIGINT NOT NULL,
  latency_lt_500ms BIGINT NOT NULL,
  latency_lt_1000ms BIGINT NOT NULL,
  latency_lt_2000ms BIGINT NOT NULL,
  latency_lt_5000ms BIGINT NOT NULL,
  latency_lt_15000ms BIGINT NOT NULL,
  latency_gte_15000ms BIGINT NOT NULL,
  updated_at_ms BIGINT NOT NULL,
  PRIMARY KEY(bucket_ms, api_key_id, provider_id, endpoint_id, upstream_key_id, api_format, model, price_version_id, price_tier_index)
);
CREATE INDEX IF NOT EXISTS idx_stats_hourly_bucket ON stats_hourly(bucket_ms);
CREATE INDEX IF NOT EXISTS idx_stats_hourly_model_bucket ON stats_hourly(model, bucket_ms);
CREATE INDEX IF NOT EXISTS idx_stats_hourly_provider_bucket ON stats_hourly(provider_id, bucket_ms);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::raw_sql(
        r#"
CREATE TABLE IF NOT EXISTS runtime_settings (
  key TEXT PRIMARY KEY,
  value_json TEXT NOT NULL,
  updated_at_ms BIGINT NOT NULL
);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::raw_sql(
        r#"
CREATE TABLE IF NOT EXISTS console_preferences (
  key TEXT PRIMARY KEY,
  value_json TEXT NOT NULL,
  updated_at_ms BIGINT NOT NULL
);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::raw_sql(
        r#"
CREATE TABLE IF NOT EXISTS request_logs (
  id TEXT PRIMARY KEY,
  time_ms BIGINT NOT NULL,
  api_key_id BIGINT NOT NULL,
  provider_id BIGINT,
  endpoint_id BIGINT,
  upstream_key_id BIGINT,
  api_format TEXT NOT NULL,
  upstream_api_format TEXT,
  model TEXT,
  http_status INTEGER,
  error_type TEXT,
  error_message TEXT,
  input_tokens BIGINT NOT NULL,
  output_tokens BIGINT NOT NULL,
  cache_read_input_tokens BIGINT NOT NULL,
  cache_creation_input_tokens BIGINT NOT NULL,
  reasoning_output_tokens BIGINT NOT NULL DEFAULT 0,
  usage_observed BOOLEAN NOT NULL DEFAULT FALSE,
  price_version_id BIGINT,
  price_tier_index INTEGER,
  t_stream_ms BIGINT,
  t_first_byte_ms BIGINT,
  t_first_token_ms BIGINT,
  duration_ms BIGINT,
  span_kind TEXT NOT NULL DEFAULT 'request',
  transport TEXT NOT NULL DEFAULT 'http',
  parent_id TEXT,
  ws_session_id TEXT,
  routing_trace_json TEXT,
  created_at_ms BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_request_logs_time ON request_logs(time_ms DESC);
CREATE INDEX IF NOT EXISTS idx_request_logs_api_key_time ON request_logs(api_key_id, time_ms DESC);
"#,
    )
    .execute(pool)
    .await?;

    sqlx::raw_sql(
        r#"
CREATE TABLE IF NOT EXISTS stats_events (
  id TEXT PRIMARY KEY,
  time_ms BIGINT NOT NULL,
  api_key_id BIGINT NOT NULL,
  provider_id BIGINT,
  endpoint_id BIGINT,
  upstream_key_id BIGINT,
  api_format TEXT NOT NULL,
  model TEXT,
  http_status INTEGER,
  error_type TEXT,
  input_tokens BIGINT NOT NULL,
  output_tokens BIGINT NOT NULL,
  cache_read_input_tokens BIGINT NOT NULL,
  cache_creation_input_tokens BIGINT NOT NULL,
  reasoning_output_tokens BIGINT NOT NULL DEFAULT 0,
  usage_observed BOOLEAN NOT NULL DEFAULT FALSE,
  price_version_id BIGINT,
  price_tier_index INTEGER,
  duration_ms BIGINT,
  created_at_ms BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_stats_events_time ON stats_events(time_ms DESC);
"#,
    )
    .execute(pool)
    .await?;

    ensure_postgres_token_usage_columns(pool).await?;
    ensure_postgres_upstream_providers_websocket_enabled(pool).await?;
    ensure_postgres_upstream_providers_beta_features(pool).await?;
    ensure_postgres_upstream_providers_request_overrides(pool).await?;
    ensure_postgres_upstream_providers_key_selection_strategy(pool).await?;
    ensure_postgres_upstream_providers_resilience(pool).await?;
    ensure_postgres_default_provider_group(pool).await?;
    ensure_postgres_request_log_span_columns(pool).await?;
    ensure_postgres_responses_via_chat_columns(pool).await?;
    crate::codex_oauth::migrate_postgres(pool).await?;
    ensure_postgres_model_prices_provider_scope(pool).await?;
    migrate_postgres_provider_model_aliases(pool).await?;
    migrate_postgres_pricing_storage(pool).await?;
    ensure_postgres_model_prices_active(pool).await?;
    crate::notification::migrate_postgres(pool).await?;
    sqlx::query("ALTER TABLE request_logs ADD COLUMN IF NOT EXISTS ttft_source TEXT")
        .execute(pool)
        .await?;
    sqlx::query(
        "ALTER TABLE request_logs ADD COLUMN IF NOT EXISTS requested_reasoning_effort TEXT",
    )
    .execute(pool)
    .await?;
    sqlx::query("ALTER TABLE request_logs ADD COLUMN IF NOT EXISTS upstream_reasoning_effort TEXT")
        .execute(pool)
        .await?;
    sqlx::query("ALTER TABLE request_logs ADD COLUMN IF NOT EXISTS requested_service_tier TEXT")
        .execute(pool)
        .await?;
    sqlx::query("ALTER TABLE request_logs ADD COLUMN IF NOT EXISTS upstream_service_tier TEXT")
        .execute(pool)
        .await?;
    sqlx::query("ALTER TABLE request_logs ADD COLUMN IF NOT EXISTS service_tier TEXT")
        .execute(pool)
        .await?;
    ensure_postgres_query_indexes(pool).await?;

    Ok(())
}

async fn ensure_sqlite_query_indexes(pool: &SqlitePool) -> Result<(), DbError> {
    sqlx::raw_sql(
        r#"
DROP INDEX IF EXISTS idx_api_keys_key_hash;
DROP INDEX IF EXISTS idx_provider_models_provider;
DROP INDEX IF EXISTS idx_upstream_key_models_key;
DROP INDEX IF EXISTS idx_model_prices_active_scope;

CREATE INDEX IF NOT EXISTS idx_model_prices_active_model_provider
  ON model_prices(model_name, provider_id)
  WHERE active != 0;

CREATE INDEX IF NOT EXISTS idx_stats_events_unpriced_time
  ON stats_events(time_ms)
  WHERE usage_observed != 0
    AND model IS NOT NULL
    AND (price_version_id IS NULL OR price_version_id <= 0 OR price_tier_index IS NULL OR price_tier_index < 0);

CREATE INDEX IF NOT EXISTS idx_request_logs_unpriced_time
  ON request_logs(time_ms)
  WHERE usage_observed != 0
    AND model IS NOT NULL
    AND span_kind IN ('request', 'ws_turn')
    AND (price_version_id IS NULL OR price_version_id <= 0 OR price_tier_index IS NULL OR price_tier_index < 0);

CREATE INDEX IF NOT EXISTS idx_stats_events_price_version_time
  ON stats_events(price_version_id, time_ms)
  WHERE price_version_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_request_logs_price_version_time
  ON request_logs(price_version_id, time_ms)
  WHERE price_version_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_request_logs_provider_time
  ON request_logs(provider_id, time_ms DESC);

CREATE INDEX IF NOT EXISTS idx_request_logs_anomaly_time
  ON request_logs(time_ms DESC)
  WHERE http_status >= 400 OR (error_type IS NOT NULL AND TRIM(error_type) <> '');
"#,
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn ensure_postgres_query_indexes(pool: &PgPool) -> Result<(), DbError> {
    sqlx::raw_sql(
        r#"
DROP INDEX IF EXISTS idx_api_keys_key_hash;
DROP INDEX IF EXISTS idx_provider_models_provider;
DROP INDEX IF EXISTS idx_upstream_key_models_key;
DROP INDEX IF EXISTS idx_model_prices_active_scope;

CREATE INDEX IF NOT EXISTS idx_model_prices_active_model_provider
  ON model_prices(model_name, provider_id)
  WHERE active;

CREATE INDEX IF NOT EXISTS idx_stats_events_unpriced_time
  ON stats_events(time_ms)
  WHERE usage_observed
    AND model IS NOT NULL
    AND (price_version_id IS NULL OR price_version_id <= 0 OR price_tier_index IS NULL OR price_tier_index < 0);

CREATE INDEX IF NOT EXISTS idx_request_logs_unpriced_time
  ON request_logs(time_ms)
  WHERE usage_observed
    AND model IS NOT NULL
    AND span_kind IN ('request', 'ws_turn')
    AND (price_version_id IS NULL OR price_version_id <= 0 OR price_tier_index IS NULL OR price_tier_index < 0);

CREATE INDEX IF NOT EXISTS idx_stats_events_price_version_time
  ON stats_events(price_version_id, time_ms)
  WHERE price_version_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_request_logs_price_version_time
  ON request_logs(price_version_id, time_ms)
  WHERE price_version_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_request_logs_provider_time
  ON request_logs(provider_id, time_ms DESC);

CREATE INDEX IF NOT EXISTS idx_request_logs_anomaly_time
  ON request_logs(time_ms DESC)
  WHERE http_status >= 400 OR (error_type IS NOT NULL AND BTRIM(error_type) <> '');
"#,
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn sqlite_column_exists(
    pool: &SqlitePool,
    table_name: &str,
    column_name: &str,
) -> Result<bool, DbError> {
    let query = format!("PRAGMA table_info({table_name})");
    let rows = sqlx::query(&query).fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .any(|row| row.get::<String, _>("name") == column_name))
}

async fn postgres_column_exists(
    pool: &PgPool,
    table_name: &str,
    column_name: &str,
) -> Result<bool, DbError> {
    let row = sqlx::query(
        r#"
SELECT EXISTS (
  SELECT 1
  FROM information_schema.columns
  WHERE table_schema = current_schema()
    AND table_name = $1
    AND column_name = $2
) AS present
"#,
    )
    .bind(table_name)
    .bind(column_name)
    .fetch_one(pool)
    .await?;
    Ok(row.get::<bool, _>("present"))
}

async fn ensure_sqlite_model_prices_provider_scope(pool: &SqlitePool) -> Result<(), DbError> {
    if !sqlite_column_exists(pool, "model_prices", "provider_id").await? {
        sqlx::query("ALTER TABLE model_prices ADD COLUMN provider_id INTEGER")
            .execute(pool)
            .await?;
    }
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_model_prices_provider_model_created ON model_prices(provider_id, model_name, created_at_ms DESC, id DESC)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn ensure_sqlite_model_prices_active(pool: &SqlitePool) -> Result<(), DbError> {
    if !sqlite_column_exists(pool, "model_prices", "active").await? {
        sqlx::query("ALTER TABLE model_prices ADD COLUMN active INTEGER NOT NULL DEFAULT 0")
            .execute(pool)
            .await?;
        sqlx::query(
            r#"
UPDATE model_prices
SET active = 1
WHERE id IN (
  SELECT current.id
  FROM model_prices AS current
  WHERE NOT EXISTS (
    SELECT 1
    FROM model_prices AS newer
    WHERE newer.model_name = current.model_name
      AND (
        newer.provider_id = current.provider_id
        OR (newer.provider_id IS NULL AND current.provider_id IS NULL)
      )
      AND (
        newer.created_at_ms > current.created_at_ms
        OR (newer.created_at_ms = current.created_at_ms AND newer.id > current.id)
      )
  )
)
"#,
        )
        .execute(pool)
        .await?;
    }
    sqlx::query(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_model_prices_one_active_scope ON model_prices(COALESCE(provider_id, -1), model_name) WHERE active != 0",
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn ensure_sqlite_upstream_providers_websocket_enabled(
    pool: &SqlitePool,
) -> Result<(), DbError> {
    if !sqlite_column_exists(pool, "upstream_providers", "websocket_enabled").await? {
        sqlx::query(
            "ALTER TABLE upstream_providers ADD COLUMN websocket_enabled INTEGER NOT NULL DEFAULT 0",
        )
        .execute(pool)
        .await?;
    }
    Ok(())
}

async fn ensure_sqlite_upstream_providers_beta_features(pool: &SqlitePool) -> Result<(), DbError> {
    if !sqlite_column_exists(pool, "upstream_providers", "beta_features").await? {
        sqlx::query(
            "ALTER TABLE upstream_providers ADD COLUMN beta_features TEXT NOT NULL DEFAULT '[]'",
        )
        .execute(pool)
        .await?;
    }
    Ok(())
}

async fn ensure_sqlite_upstream_providers_request_overrides(
    pool: &SqlitePool,
) -> Result<(), DbError> {
    if !sqlite_column_exists(pool, "upstream_providers", "request_overrides_json").await? {
        sqlx::query(
            "ALTER TABLE upstream_providers ADD COLUMN request_overrides_json TEXT NOT NULL DEFAULT '{\"headers\":[],\"body\":[]}'",
        )
        .execute(pool)
        .await?;
    }
    Ok(())
}

async fn ensure_sqlite_upstream_providers_key_selection_strategy(
    pool: &SqlitePool,
) -> Result<(), DbError> {
    if !sqlite_column_exists(pool, "upstream_providers", "key_selection_strategy").await? {
        sqlx::query(
            "ALTER TABLE upstream_providers ADD COLUMN key_selection_strategy TEXT NOT NULL DEFAULT 'round_robin'",
        )
        .execute(pool)
        .await?;
    }
    Ok(())
}

async fn ensure_sqlite_upstream_providers_resilience(pool: &SqlitePool) -> Result<(), DbError> {
    let columns = [
        (
            "max_attempts",
            "ALTER TABLE upstream_providers ADD COLUMN max_attempts INTEGER NOT NULL DEFAULT 2",
        ),
        (
            "max_concurrency",
            "ALTER TABLE upstream_providers ADD COLUMN max_concurrency INTEGER",
        ),
        (
            "circuit_breaker_enabled",
            "ALTER TABLE upstream_providers ADD COLUMN circuit_breaker_enabled INTEGER NOT NULL DEFAULT 1",
        ),
        (
            "circuit_breaker_failure_threshold",
            "ALTER TABLE upstream_providers ADD COLUMN circuit_breaker_failure_threshold INTEGER NOT NULL DEFAULT 3",
        ),
        (
            "circuit_breaker_open_ms",
            "ALTER TABLE upstream_providers ADD COLUMN circuit_breaker_open_ms INTEGER NOT NULL DEFAULT 30000",
        ),
        (
            "circuit_breaker_half_open_success_threshold",
            "ALTER TABLE upstream_providers ADD COLUMN circuit_breaker_half_open_success_threshold INTEGER NOT NULL DEFAULT 2",
        ),
    ];

    for (column, statement) in columns {
        if !sqlite_column_exists(pool, "upstream_providers", column).await? {
            sqlx::query(statement).execute(pool).await?;
        }
    }
    Ok(())
}

async fn ensure_sqlite_default_provider_group(pool: &SqlitePool) -> Result<(), DbError> {
    sqlx::query(
        r#"
INSERT INTO provider_groups (name, normalized_name, is_default, created_at_ms, updated_at_ms)
SELECT 'default', 'default', 1, 0, 0
WHERE NOT EXISTS (SELECT 1 FROM provider_groups WHERE normalized_name = 'default')
"#,
    )
    .execute(pool)
    .await?;
    sqlx::query("UPDATE provider_groups SET is_default = 1 WHERE normalized_name = 'default'")
        .execute(pool)
        .await?;
    sqlx::query(
        r#"
INSERT OR IGNORE INTO provider_group_providers (group_id, provider_id, priority_override, created_at_ms, updated_at_ms)
SELECT group_row.id, provider.id, NULL, 0, 0
FROM provider_groups group_row
CROSS JOIN upstream_providers provider
WHERE group_row.normalized_name = 'default'
  AND NOT EXISTS (
    SELECT 1 FROM provider_group_providers membership WHERE membership.provider_id = provider.id
  )
"#,
    )
    .execute(pool)
    .await?;
    sqlx::query(
        r#"
INSERT OR IGNORE INTO provider_group_api_keys (group_id, api_key_id, created_at_ms)
SELECT group_row.id, api_key.id, 0
FROM provider_groups group_row
CROSS JOIN api_keys api_key
WHERE group_row.normalized_name = 'default'
  AND NOT EXISTS (
    SELECT 1 FROM provider_group_api_keys membership WHERE membership.api_key_id = api_key.id
  )
"#,
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn migrate_sqlite_provider_model_aliases(pool: &SqlitePool) -> Result<(), DbError> {
    let rows = sqlx::query(
        r#"
SELECT provider_id, upstream_model, alias, enabled, created_at_ms, updated_at_ms
FROM provider_models
WHERE alias IS NOT NULL AND alias <> ''
"#,
    )
    .fetch_all(pool)
    .await?;

    for row in rows {
        let alias = row.get::<String, _>("alias");
        let created_at_ms = row.get::<i64, _>("created_at_ms");
        let updated_at_ms = row.get::<i64, _>("updated_at_ms");
        sqlx::query(
            r#"
INSERT INTO model_aliases (name, enabled, mode, created_at_ms, updated_at_ms)
VALUES (?, 1, 'ordered', ?, ?)
ON CONFLICT(name) DO NOTHING
"#,
        )
        .bind(&alias)
        .bind(created_at_ms)
        .bind(updated_at_ms)
        .execute(pool)
        .await?;

        let alias_row = sqlx::query("SELECT id FROM model_aliases WHERE name = ?")
            .bind(&alias)
            .fetch_one(pool)
            .await?;
        let alias_id = alias_row.get::<i64, _>("id");
        sqlx::query(
            r#"
INSERT INTO model_alias_targets (alias_id, provider_id, upstream_model, enabled, priority, weight, created_at_ms, updated_at_ms)
SELECT ?, ?, ?, ?, 100, 1, ?, ?
WHERE NOT EXISTS (
  SELECT 1 FROM model_alias_targets
  WHERE alias_id = ? AND provider_id = ? AND upstream_model = ?
)
"#,
        )
        .bind(alias_id)
        .bind(row.get::<i64, _>("provider_id"))
        .bind(row.get::<String, _>("upstream_model"))
        .bind(row.get::<i64, _>("enabled"))
        .bind(created_at_ms)
        .bind(updated_at_ms)
        .bind(alias_id)
        .bind(row.get::<i64, _>("provider_id"))
        .bind(row.get::<String, _>("upstream_model"))
        .execute(pool)
        .await?;
    }

    Ok(())
}

async fn ensure_sqlite_token_usage_columns(pool: &SqlitePool) -> Result<(), DbError> {
    if !sqlite_column_exists(pool, "request_logs", "reasoning_output_tokens").await? {
        sqlx::query(
            "ALTER TABLE request_logs ADD COLUMN reasoning_output_tokens INTEGER NOT NULL DEFAULT 0",
        )
        .execute(pool)
        .await?;
    }
    if !sqlite_column_exists(pool, "request_logs", "usage_observed").await? {
        sqlx::query(
            "ALTER TABLE request_logs ADD COLUMN usage_observed INTEGER NOT NULL DEFAULT 0",
        )
        .execute(pool)
        .await?;
    }
    if !sqlite_column_exists(pool, "stats_daily", "reasoning_output_tokens").await? {
        sqlx::query(
            "ALTER TABLE stats_daily ADD COLUMN reasoning_output_tokens INTEGER NOT NULL DEFAULT 0",
        )
        .execute(pool)
        .await?;
    }
    if !sqlite_column_exists(pool, "stats_daily", "usage_observed_requests").await? {
        sqlx::query(
            "ALTER TABLE stats_daily ADD COLUMN usage_observed_requests INTEGER NOT NULL DEFAULT 0",
        )
        .execute(pool)
        .await?;
    }
    Ok(())
}

async fn ensure_sqlite_request_log_span_columns(pool: &SqlitePool) -> Result<(), DbError> {
    if !sqlite_column_exists(pool, "request_logs", "span_kind").await? {
        sqlx::query(
            "ALTER TABLE request_logs ADD COLUMN span_kind TEXT NOT NULL DEFAULT 'request'",
        )
        .execute(pool)
        .await?;
    }
    if !sqlite_column_exists(pool, "request_logs", "transport").await? {
        sqlx::query("ALTER TABLE request_logs ADD COLUMN transport TEXT NOT NULL DEFAULT 'http'")
            .execute(pool)
            .await?;
    }
    if !sqlite_column_exists(pool, "request_logs", "parent_id").await? {
        sqlx::query("ALTER TABLE request_logs ADD COLUMN parent_id TEXT")
            .execute(pool)
            .await?;
    }
    if !sqlite_column_exists(pool, "request_logs", "ws_session_id").await? {
        sqlx::query("ALTER TABLE request_logs ADD COLUMN ws_session_id TEXT")
            .execute(pool)
            .await?;
    }
    if !sqlite_column_exists(pool, "request_logs", "routing_trace_json").await? {
        sqlx::query("ALTER TABLE request_logs ADD COLUMN routing_trace_json TEXT")
            .execute(pool)
            .await?;
    }
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_request_logs_parent_time ON request_logs(parent_id, time_ms ASC)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn ensure_sqlite_responses_via_chat_columns(pool: &SqlitePool) -> Result<(), DbError> {
    if !sqlite_column_exists(pool, "provider_models", "available").await? {
        sqlx::query("ALTER TABLE provider_models ADD COLUMN available INTEGER NOT NULL DEFAULT 1")
            .execute(pool)
            .await?;
    }
    if !sqlite_column_exists(pool, "provider_models", "responses_via_chat_enabled").await? {
        sqlx::query(
            "ALTER TABLE provider_models ADD COLUMN responses_via_chat_enabled INTEGER NOT NULL DEFAULT 0",
        )
        .execute(pool)
        .await?;
    }
    if !sqlite_column_exists(pool, "provider_models", "messages_via_chat_enabled").await? {
        sqlx::query(
            "ALTER TABLE provider_models ADD COLUMN messages_via_chat_enabled INTEGER NOT NULL DEFAULT 0",
        )
        .execute(pool)
        .await?;
    }
    if !sqlite_column_exists(pool, "provider_models", "messages_via_responses_enabled").await? {
        sqlx::query(
            "ALTER TABLE provider_models ADD COLUMN messages_via_responses_enabled INTEGER NOT NULL DEFAULT 0",
        )
        .execute(pool)
        .await?;
    }
    if !sqlite_column_exists(pool, "request_logs", "upstream_api_format").await? {
        sqlx::query("ALTER TABLE request_logs ADD COLUMN upstream_api_format TEXT")
            .execute(pool)
            .await?;
    }
    Ok(())
}

async fn ensure_postgres_model_prices_provider_scope(pool: &PgPool) -> Result<(), DbError> {
    sqlx::query("ALTER TABLE model_prices ADD COLUMN IF NOT EXISTS provider_id BIGINT")
        .execute(pool)
        .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_model_prices_provider_model_created ON model_prices(provider_id, model_name, created_at_ms DESC, id DESC)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn ensure_postgres_model_prices_active(pool: &PgPool) -> Result<(), DbError> {
    if !postgres_column_exists(pool, "model_prices", "active").await? {
        sqlx::query("ALTER TABLE model_prices ADD COLUMN active BOOLEAN NOT NULL DEFAULT FALSE")
            .execute(pool)
            .await?;
        sqlx::query(
            r#"
WITH latest AS (
  SELECT DISTINCT ON (provider_id, model_name) id
  FROM model_prices
  ORDER BY provider_id, model_name, created_at_ms DESC, id DESC
)
UPDATE model_prices
SET active = TRUE
WHERE id IN (SELECT id FROM latest)
"#,
        )
        .execute(pool)
        .await?;
    }
    sqlx::query(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_model_prices_one_active_scope ON model_prices(COALESCE(provider_id, -1), model_name) WHERE active",
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn ensure_postgres_upstream_providers_websocket_enabled(
    pool: &PgPool,
) -> Result<(), DbError> {
    sqlx::query(
        "ALTER TABLE upstream_providers ADD COLUMN IF NOT EXISTS websocket_enabled BOOLEAN NOT NULL DEFAULT FALSE",
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn ensure_postgres_upstream_providers_beta_features(pool: &PgPool) -> Result<(), DbError> {
    sqlx::query(
        "ALTER TABLE upstream_providers ADD COLUMN IF NOT EXISTS beta_features TEXT NOT NULL DEFAULT '[]'",
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn ensure_postgres_upstream_providers_request_overrides(
    pool: &PgPool,
) -> Result<(), DbError> {
    sqlx::query(
        "ALTER TABLE upstream_providers ADD COLUMN IF NOT EXISTS request_overrides_json TEXT NOT NULL DEFAULT '{\"headers\":[],\"body\":[]}'",
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn ensure_postgres_upstream_providers_key_selection_strategy(
    pool: &PgPool,
) -> Result<(), DbError> {
    sqlx::query(
        "ALTER TABLE upstream_providers ADD COLUMN IF NOT EXISTS key_selection_strategy TEXT NOT NULL DEFAULT 'round_robin'",
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn ensure_postgres_upstream_providers_resilience(pool: &PgPool) -> Result<(), DbError> {
    sqlx::raw_sql(
        r#"
ALTER TABLE upstream_providers ADD COLUMN IF NOT EXISTS max_attempts INTEGER NOT NULL DEFAULT 2;
ALTER TABLE upstream_providers ADD COLUMN IF NOT EXISTS max_concurrency INTEGER;
ALTER TABLE upstream_providers ADD COLUMN IF NOT EXISTS circuit_breaker_enabled BOOLEAN NOT NULL DEFAULT TRUE;
ALTER TABLE upstream_providers ADD COLUMN IF NOT EXISTS circuit_breaker_failure_threshold INTEGER NOT NULL DEFAULT 3;
ALTER TABLE upstream_providers ADD COLUMN IF NOT EXISTS circuit_breaker_open_ms BIGINT NOT NULL DEFAULT 30000;
ALTER TABLE upstream_providers ADD COLUMN IF NOT EXISTS circuit_breaker_half_open_success_threshold INTEGER NOT NULL DEFAULT 2;
"#,
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn ensure_postgres_default_provider_group(pool: &PgPool) -> Result<(), DbError> {
    sqlx::query(
        r#"
INSERT INTO provider_groups (name, normalized_name, is_default, created_at_ms, updated_at_ms)
VALUES ('default', 'default', TRUE, 0, 0)
ON CONFLICT(normalized_name) DO UPDATE SET is_default = TRUE
"#,
    )
    .execute(pool)
    .await?;
    sqlx::query(
        r#"
INSERT INTO provider_group_providers (group_id, provider_id, priority_override, created_at_ms, updated_at_ms)
SELECT group_row.id, provider.id, NULL, 0, 0
FROM provider_groups group_row
CROSS JOIN upstream_providers provider
WHERE group_row.normalized_name = 'default'
  AND NOT EXISTS (
    SELECT 1 FROM provider_group_providers membership WHERE membership.provider_id = provider.id
  )
ON CONFLICT(group_id, provider_id) DO NOTHING
"#,
    )
    .execute(pool)
    .await?;
    sqlx::query(
        r#"
INSERT INTO provider_group_api_keys (group_id, api_key_id, created_at_ms)
SELECT group_row.id, api_key.id, 0
FROM provider_groups group_row
CROSS JOIN api_keys api_key
WHERE group_row.normalized_name = 'default'
  AND NOT EXISTS (
    SELECT 1 FROM provider_group_api_keys membership WHERE membership.api_key_id = api_key.id
  )
ON CONFLICT(group_id, api_key_id) DO NOTHING
"#,
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn migrate_postgres_provider_model_aliases(pool: &PgPool) -> Result<(), DbError> {
    let rows = sqlx::query(
        r#"
SELECT provider_id, upstream_model, alias, enabled, created_at_ms, updated_at_ms
FROM provider_models
WHERE alias IS NOT NULL AND alias <> ''
"#,
    )
    .fetch_all(pool)
    .await?;

    for row in rows {
        let alias = row.get::<String, _>("alias");
        let created_at_ms = row.get::<i64, _>("created_at_ms");
        let updated_at_ms = row.get::<i64, _>("updated_at_ms");
        sqlx::query(
            r#"
INSERT INTO model_aliases (name, enabled, mode, created_at_ms, updated_at_ms)
VALUES ($1, TRUE, 'ordered', $2, $3)
ON CONFLICT(name) DO NOTHING
"#,
        )
        .bind(&alias)
        .bind(created_at_ms)
        .bind(updated_at_ms)
        .execute(pool)
        .await?;

        let alias_row = sqlx::query("SELECT id FROM model_aliases WHERE name = $1")
            .bind(&alias)
            .fetch_one(pool)
            .await?;
        let alias_id = alias_row.get::<i64, _>("id");
        sqlx::query(
            r#"
INSERT INTO model_alias_targets (alias_id, provider_id, upstream_model, enabled, priority, weight, created_at_ms, updated_at_ms)
SELECT $1, $2, $3, $4, 100, 1, $5, $6
WHERE NOT EXISTS (
  SELECT 1 FROM model_alias_targets
  WHERE alias_id = $7 AND provider_id = $8 AND upstream_model = $9
)
"#,
        )
        .bind(alias_id)
        .bind(row.get::<i64, _>("provider_id"))
        .bind(row.get::<String, _>("upstream_model"))
        .bind(row.get::<bool, _>("enabled"))
        .bind(created_at_ms)
        .bind(updated_at_ms)
        .bind(alias_id)
        .bind(row.get::<i64, _>("provider_id"))
        .bind(row.get::<String, _>("upstream_model"))
        .execute(pool)
        .await?;
    }

    Ok(())
}

async fn migrate_sqlite_pricing_storage(pool: &SqlitePool) -> Result<(), DbError> {
    ensure_sqlite_column(
        pool,
        "stats_events",
        "reasoning_output_tokens",
        "INTEGER NOT NULL DEFAULT 0",
    )
    .await?;
    ensure_sqlite_column(
        pool,
        "stats_events",
        "usage_observed",
        "INTEGER NOT NULL DEFAULT 0",
    )
    .await?;
    ensure_sqlite_column(
        pool,
        "stats_hourly",
        "reasoning_output_tokens",
        "INTEGER NOT NULL DEFAULT 0",
    )
    .await?;
    ensure_sqlite_column(
        pool,
        "stats_hourly",
        "usage_observed_requests",
        "INTEGER NOT NULL DEFAULT 0",
    )
    .await?;

    rebuild_sqlite_model_prices_without_provider_fk(pool).await?;
    rebuild_sqlite_stats_daily_without_cost(pool).await?;
    rebuild_sqlite_stats_hourly_for_pricing(pool).await?;
    rebuild_sqlite_request_logs_for_pricing(pool).await?;
    rebuild_sqlite_stats_events_for_pricing(pool).await?;
    Ok(())
}

async fn ensure_sqlite_column(
    pool: &SqlitePool,
    table: &str,
    column: &str,
    definition: &str,
) -> Result<(), DbError> {
    if sqlite_column_exists(pool, table, column).await? {
        return Ok(());
    }
    let sql = format!("ALTER TABLE {table} ADD COLUMN {column} {definition}");
    sqlx::query(&sql).execute(pool).await?;
    Ok(())
}

async fn sqlite_column_is_in_primary_key(
    pool: &SqlitePool,
    table: &str,
    column: &str,
) -> Result<bool, DbError> {
    let rows = sqlx::query(&format!("PRAGMA table_info({table})"))
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .any(|row| row.get::<String, _>("name") == column && row.get::<i64, _>("pk") > 0))
}

async fn rebuild_sqlite_model_prices_without_provider_fk(pool: &SqlitePool) -> Result<(), DbError> {
    let foreign_keys = sqlx::query("PRAGMA foreign_key_list(model_prices)")
        .fetch_all(pool)
        .await?;
    let has_provider_fk = foreign_keys.into_iter().any(|row| {
        row.get::<String, _>("table") == "upstream_providers"
            && row.get::<String, _>("from") == "provider_id"
    });
    if !has_provider_fk {
        return Ok(());
    }

    let mut tx = pool.begin().await?;
    sqlx::query("ALTER TABLE model_prices RENAME TO model_prices_legacy_pricing")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        r#"
CREATE TABLE model_prices (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  provider_id INTEGER,
  model_name TEXT NOT NULL,
  price_data_json TEXT NOT NULL,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL
)
"#,
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        r#"
INSERT INTO model_prices (id, provider_id, model_name, price_data_json, created_at_ms, updated_at_ms)
SELECT id, provider_id, model_name, price_data_json, created_at_ms, updated_at_ms
FROM model_prices_legacy_pricing
"#,
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query("DROP TABLE model_prices_legacy_pricing")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "CREATE INDEX idx_model_prices_model_created ON model_prices(model_name, created_at_ms DESC, id DESC)",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "CREATE INDEX idx_model_prices_provider_model_created ON model_prices(provider_id, model_name, created_at_ms DESC, id DESC)",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn rebuild_sqlite_stats_daily_without_cost(pool: &SqlitePool) -> Result<(), DbError> {
    if !sqlite_column_exists(pool, "stats_daily", "cost_total_usd").await? {
        return Ok(());
    }

    let mut tx = pool.begin().await?;
    sqlx::query("ALTER TABLE stats_daily RENAME TO stats_daily_legacy_pricing")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        r#"
CREATE TABLE stats_daily (
  date TEXT NOT NULL,
  api_key_id INTEGER NOT NULL,
  request_success INTEGER NOT NULL,
  request_failed INTEGER NOT NULL,
  input_tokens INTEGER NOT NULL,
  output_tokens INTEGER NOT NULL,
  cache_read_input_tokens INTEGER NOT NULL,
  cache_creation_input_tokens INTEGER NOT NULL,
  reasoning_output_tokens INTEGER NOT NULL DEFAULT 0,
  usage_observed_requests INTEGER NOT NULL DEFAULT 0,
  wait_time_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  PRIMARY KEY(date, api_key_id)
)
"#,
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        r#"
INSERT INTO stats_daily (
  date, api_key_id, request_success, request_failed,
  input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
  reasoning_output_tokens, usage_observed_requests, wait_time_ms, updated_at_ms
)
SELECT
  date, api_key_id, request_success, request_failed,
  input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
  reasoning_output_tokens, usage_observed_requests, wait_time_ms, updated_at_ms
FROM stats_daily_legacy_pricing
"#,
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query("DROP TABLE stats_daily_legacy_pricing")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

async fn rebuild_sqlite_stats_hourly_for_pricing(pool: &SqlitePool) -> Result<(), DbError> {
    let has_price_version = sqlite_column_exists(pool, "stats_hourly", "price_version_id").await?;
    let has_price_tier = sqlite_column_exists(pool, "stats_hourly", "price_tier_index").await?;
    let has_cost = sqlite_column_exists(pool, "stats_hourly", "cost_total_usd").await?;
    let pricing_in_primary_key = has_price_version
        && has_price_tier
        && sqlite_column_is_in_primary_key(pool, "stats_hourly", "price_version_id").await?
        && sqlite_column_is_in_primary_key(pool, "stats_hourly", "price_tier_index").await?;
    if !has_cost && has_price_version && has_price_tier && pricing_in_primary_key {
        return Ok(());
    }
    let price_version_select = if has_price_version {
        "price_version_id"
    } else {
        "0"
    };
    let price_tier_select = if has_price_tier {
        "price_tier_index"
    } else {
        "-1"
    };

    let mut tx = pool.begin().await?;
    sqlx::query("ALTER TABLE stats_hourly RENAME TO stats_hourly_legacy_pricing")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        r#"
CREATE TABLE stats_hourly (
  bucket_ms INTEGER NOT NULL,
  api_key_id INTEGER NOT NULL,
  provider_id INTEGER NOT NULL,
  endpoint_id INTEGER NOT NULL,
  upstream_key_id INTEGER NOT NULL,
  api_format TEXT NOT NULL,
  model TEXT NOT NULL,
  price_version_id INTEGER NOT NULL DEFAULT 0,
  price_tier_index INTEGER NOT NULL DEFAULT -1,
  request_success INTEGER NOT NULL,
  request_failed INTEGER NOT NULL,
  input_tokens INTEGER NOT NULL,
  output_tokens INTEGER NOT NULL,
  cache_read_input_tokens INTEGER NOT NULL,
  cache_creation_input_tokens INTEGER NOT NULL,
  reasoning_output_tokens INTEGER NOT NULL,
  usage_observed_requests INTEGER NOT NULL,
  wait_time_ms INTEGER NOT NULL,
  latency_lt_500ms INTEGER NOT NULL,
  latency_lt_1000ms INTEGER NOT NULL,
  latency_lt_2000ms INTEGER NOT NULL,
  latency_lt_5000ms INTEGER NOT NULL,
  latency_lt_15000ms INTEGER NOT NULL,
  latency_gte_15000ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  PRIMARY KEY(bucket_ms, api_key_id, provider_id, endpoint_id, upstream_key_id, api_format, model, price_version_id, price_tier_index)
)
"#,
    )
    .execute(&mut *tx)
    .await?;
    let insert_sql = format!(
        r#"
INSERT INTO stats_hourly (
  bucket_ms, api_key_id, provider_id, endpoint_id, upstream_key_id, api_format, model,
  price_version_id, price_tier_index, request_success, request_failed,
  input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
  reasoning_output_tokens, usage_observed_requests, wait_time_ms,
  latency_lt_500ms, latency_lt_1000ms, latency_lt_2000ms, latency_lt_5000ms,
  latency_lt_15000ms, latency_gte_15000ms, updated_at_ms
)
SELECT
  bucket_ms, api_key_id, provider_id, endpoint_id, upstream_key_id, api_format, model,
  {price_version_select}, {price_tier_select}, request_success, request_failed,
  input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
  reasoning_output_tokens, usage_observed_requests, wait_time_ms,
  latency_lt_500ms, latency_lt_1000ms, latency_lt_2000ms, latency_lt_5000ms,
  latency_lt_15000ms, latency_gte_15000ms, updated_at_ms
FROM stats_hourly_legacy_pricing
"#,
    );
    sqlx::query(&insert_sql).execute(&mut *tx).await?;
    sqlx::query("DROP TABLE stats_hourly_legacy_pricing")
        .execute(&mut *tx)
        .await?;
    sqlx::query("CREATE INDEX idx_stats_hourly_bucket ON stats_hourly(bucket_ms)")
        .execute(&mut *tx)
        .await?;
    sqlx::query("CREATE INDEX idx_stats_hourly_model_bucket ON stats_hourly(model, bucket_ms)")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "CREATE INDEX idx_stats_hourly_provider_bucket ON stats_hourly(provider_id, bucket_ms)",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn rebuild_sqlite_request_logs_for_pricing(pool: &SqlitePool) -> Result<(), DbError> {
    let has_price_version = sqlite_column_exists(pool, "request_logs", "price_version_id").await?;
    let has_price_tier = sqlite_column_exists(pool, "request_logs", "price_tier_index").await?;
    let has_cost = sqlite_column_exists(pool, "request_logs", "cost_total_usd").await?;
    if !has_cost && has_price_version && has_price_tier {
        return Ok(());
    }
    let price_version_select = if has_price_version {
        "price_version_id"
    } else {
        "NULL"
    };
    let price_tier_select = if has_price_tier {
        "price_tier_index"
    } else {
        "NULL"
    };

    let mut tx = pool.begin().await?;
    sqlx::query("ALTER TABLE request_logs RENAME TO request_logs_legacy_pricing")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        r#"
CREATE TABLE request_logs (
  id TEXT PRIMARY KEY,
  time_ms INTEGER NOT NULL,
  api_key_id INTEGER NOT NULL,
  provider_id INTEGER,
  endpoint_id INTEGER,
  upstream_key_id INTEGER,
  api_format TEXT NOT NULL,
  model TEXT,
  http_status INTEGER,
  error_type TEXT,
  error_message TEXT,
  input_tokens INTEGER NOT NULL,
  output_tokens INTEGER NOT NULL,
  cache_read_input_tokens INTEGER NOT NULL,
  cache_creation_input_tokens INTEGER NOT NULL,
  reasoning_output_tokens INTEGER NOT NULL DEFAULT 0,
  usage_observed INTEGER NOT NULL DEFAULT 0,
  price_version_id INTEGER,
  price_tier_index INTEGER,
  t_stream_ms INTEGER,
  t_first_byte_ms INTEGER,
  t_first_token_ms INTEGER,
  duration_ms INTEGER,
  span_kind TEXT NOT NULL DEFAULT 'request',
  transport TEXT NOT NULL DEFAULT 'http',
  parent_id TEXT,
  ws_session_id TEXT,
  created_at_ms INTEGER NOT NULL
)
"#,
    )
    .execute(&mut *tx)
    .await?;
    let insert_sql = format!(
        r#"
INSERT INTO request_logs (
  id, time_ms, api_key_id, provider_id, endpoint_id, upstream_key_id,
  api_format, model, http_status, error_type, error_message,
  input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
  reasoning_output_tokens, usage_observed, price_version_id, price_tier_index,
  t_stream_ms, t_first_byte_ms, t_first_token_ms, duration_ms,
  span_kind, transport, parent_id, ws_session_id, created_at_ms
)
SELECT
  id, time_ms, api_key_id, provider_id, endpoint_id, upstream_key_id,
  api_format, model, http_status, error_type, error_message,
  input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
  reasoning_output_tokens, usage_observed, {price_version_select}, {price_tier_select},
  t_stream_ms, t_first_byte_ms, t_first_token_ms, duration_ms,
  span_kind, transport, parent_id, ws_session_id, created_at_ms
FROM request_logs_legacy_pricing
"#,
    );
    sqlx::query(&insert_sql).execute(&mut *tx).await?;
    sqlx::query("DROP TABLE request_logs_legacy_pricing")
        .execute(&mut *tx)
        .await?;
    sqlx::query("CREATE INDEX idx_request_logs_time ON request_logs(time_ms DESC)")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "CREATE INDEX idx_request_logs_api_key_time ON request_logs(api_key_id, time_ms DESC)",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "CREATE INDEX idx_request_logs_parent_time ON request_logs(parent_id, time_ms ASC)",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn rebuild_sqlite_stats_events_for_pricing(pool: &SqlitePool) -> Result<(), DbError> {
    let has_price_version = sqlite_column_exists(pool, "stats_events", "price_version_id").await?;
    let has_price_tier = sqlite_column_exists(pool, "stats_events", "price_tier_index").await?;
    let has_cost = sqlite_column_exists(pool, "stats_events", "cost_total_usd").await?;
    if !has_cost && has_price_version && has_price_tier {
        return Ok(());
    }
    let price_version_select = if has_price_version {
        "price_version_id"
    } else {
        "NULL"
    };
    let price_tier_select = if has_price_tier {
        "price_tier_index"
    } else {
        "NULL"
    };

    let mut tx = pool.begin().await?;
    sqlx::query("ALTER TABLE stats_events RENAME TO stats_events_legacy_pricing")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        r#"
CREATE TABLE stats_events (
  id TEXT PRIMARY KEY,
  time_ms INTEGER NOT NULL,
  api_key_id INTEGER NOT NULL,
  provider_id INTEGER,
  endpoint_id INTEGER,
  upstream_key_id INTEGER,
  api_format TEXT NOT NULL,
  model TEXT,
  http_status INTEGER,
  error_type TEXT,
  input_tokens INTEGER NOT NULL,
  output_tokens INTEGER NOT NULL,
  cache_read_input_tokens INTEGER NOT NULL,
  cache_creation_input_tokens INTEGER NOT NULL,
  reasoning_output_tokens INTEGER NOT NULL DEFAULT 0,
  usage_observed INTEGER NOT NULL DEFAULT 0,
  price_version_id INTEGER,
  price_tier_index INTEGER,
  duration_ms INTEGER,
  created_at_ms INTEGER NOT NULL
)
"#,
    )
    .execute(&mut *tx)
    .await?;
    let insert_sql = format!(
        r#"
INSERT INTO stats_events (
  id, time_ms, api_key_id, provider_id, endpoint_id, upstream_key_id,
  api_format, model, http_status, error_type,
  input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
  reasoning_output_tokens, usage_observed, price_version_id, price_tier_index,
  duration_ms, created_at_ms
)
SELECT
  id, time_ms, api_key_id, provider_id, endpoint_id, upstream_key_id,
  api_format, model, http_status, error_type,
  input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
  reasoning_output_tokens, usage_observed, {price_version_select}, {price_tier_select},
  duration_ms, created_at_ms
FROM stats_events_legacy_pricing
"#,
    );
    sqlx::query(&insert_sql).execute(&mut *tx).await?;
    sqlx::query("DROP TABLE stats_events_legacy_pricing")
        .execute(&mut *tx)
        .await?;
    sqlx::query("CREATE INDEX idx_stats_events_time ON stats_events(time_ms DESC)")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

async fn migrate_postgres_pricing_storage(pool: &PgPool) -> Result<(), DbError> {
    sqlx::query("ALTER TABLE model_prices DROP CONSTRAINT IF EXISTS model_prices_provider_id_fkey")
        .execute(pool)
        .await?;

    sqlx::query("ALTER TABLE request_logs ADD COLUMN IF NOT EXISTS price_version_id BIGINT")
        .execute(pool)
        .await?;
    sqlx::query("ALTER TABLE request_logs ADD COLUMN IF NOT EXISTS price_tier_index INTEGER")
        .execute(pool)
        .await?;
    sqlx::query("ALTER TABLE request_logs DROP COLUMN IF EXISTS cost_in_usd")
        .execute(pool)
        .await?;
    sqlx::query("ALTER TABLE request_logs DROP COLUMN IF EXISTS cost_out_usd")
        .execute(pool)
        .await?;
    sqlx::query("ALTER TABLE request_logs DROP COLUMN IF EXISTS cost_total_usd")
        .execute(pool)
        .await?;

    sqlx::query("ALTER TABLE stats_events ADD COLUMN IF NOT EXISTS price_version_id BIGINT")
        .execute(pool)
        .await?;
    sqlx::query("ALTER TABLE stats_events ADD COLUMN IF NOT EXISTS price_tier_index INTEGER")
        .execute(pool)
        .await?;
    sqlx::query("ALTER TABLE stats_events DROP COLUMN IF EXISTS cost_total_usd")
        .execute(pool)
        .await?;

    sqlx::query("ALTER TABLE stats_daily DROP COLUMN IF EXISTS cost_in_usd")
        .execute(pool)
        .await?;
    sqlx::query("ALTER TABLE stats_daily DROP COLUMN IF EXISTS cost_out_usd")
        .execute(pool)
        .await?;
    sqlx::query("ALTER TABLE stats_daily DROP COLUMN IF EXISTS cost_total_usd")
        .execute(pool)
        .await?;

    sqlx::query(
        "ALTER TABLE stats_hourly ADD COLUMN IF NOT EXISTS price_version_id BIGINT NOT NULL DEFAULT 0",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "ALTER TABLE stats_hourly ADD COLUMN IF NOT EXISTS price_tier_index INTEGER NOT NULL DEFAULT -1",
    )
    .execute(pool)
    .await?;
    sqlx::query("ALTER TABLE stats_hourly DROP COLUMN IF EXISTS cost_in_usd")
        .execute(pool)
        .await?;
    sqlx::query("ALTER TABLE stats_hourly DROP COLUMN IF EXISTS cost_out_usd")
        .execute(pool)
        .await?;
    sqlx::query("ALTER TABLE stats_hourly DROP COLUMN IF EXISTS cost_total_usd")
        .execute(pool)
        .await?;
    let primary_key = sqlx::query(
        r#"
SELECT pg_get_constraintdef(oid) AS definition
FROM pg_constraint
WHERE conrelid = 'stats_hourly'::regclass AND contype = 'p'
"#,
    )
    .fetch_optional(pool)
    .await?;
    let pricing_is_in_primary_key = primary_key.is_some_and(|row| {
        let definition = row.get::<String, _>("definition");
        definition.contains("price_version_id") && definition.contains("price_tier_index")
    });
    if !pricing_is_in_primary_key {
        sqlx::query("ALTER TABLE stats_hourly DROP CONSTRAINT IF EXISTS stats_hourly_pkey")
            .execute(pool)
            .await?;
        sqlx::query(
            r#"
ALTER TABLE stats_hourly
ADD CONSTRAINT stats_hourly_pkey PRIMARY KEY (
  bucket_ms, api_key_id, provider_id, endpoint_id, upstream_key_id,
  api_format, model, price_version_id, price_tier_index
)
"#,
        )
        .execute(pool)
        .await?;
    }
    Ok(())
}

async fn ensure_postgres_token_usage_columns(pool: &PgPool) -> Result<(), DbError> {
    sqlx::query(
        "ALTER TABLE request_logs ADD COLUMN IF NOT EXISTS reasoning_output_tokens BIGINT NOT NULL DEFAULT 0",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "ALTER TABLE request_logs ADD COLUMN IF NOT EXISTS usage_observed BOOLEAN NOT NULL DEFAULT FALSE",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "ALTER TABLE stats_daily ADD COLUMN IF NOT EXISTS reasoning_output_tokens BIGINT NOT NULL DEFAULT 0",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "ALTER TABLE stats_daily ADD COLUMN IF NOT EXISTS usage_observed_requests BIGINT NOT NULL DEFAULT 0",
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn ensure_postgres_request_log_span_columns(pool: &PgPool) -> Result<(), DbError> {
    sqlx::query(
        "ALTER TABLE request_logs ADD COLUMN IF NOT EXISTS span_kind TEXT NOT NULL DEFAULT 'request'",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "ALTER TABLE request_logs ADD COLUMN IF NOT EXISTS transport TEXT NOT NULL DEFAULT 'http'",
    )
    .execute(pool)
    .await?;
    sqlx::query("ALTER TABLE request_logs ADD COLUMN IF NOT EXISTS parent_id TEXT")
        .execute(pool)
        .await?;
    sqlx::query("ALTER TABLE request_logs ADD COLUMN IF NOT EXISTS ws_session_id TEXT")
        .execute(pool)
        .await?;
    sqlx::query("ALTER TABLE request_logs ADD COLUMN IF NOT EXISTS routing_trace_json TEXT")
        .execute(pool)
        .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_request_logs_parent_time ON request_logs(parent_id, time_ms ASC)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn ensure_postgres_responses_via_chat_columns(pool: &PgPool) -> Result<(), DbError> {
    sqlx::query(
        "ALTER TABLE provider_models ADD COLUMN IF NOT EXISTS available BOOLEAN NOT NULL DEFAULT TRUE",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "ALTER TABLE provider_models ADD COLUMN IF NOT EXISTS responses_via_chat_enabled BOOLEAN NOT NULL DEFAULT FALSE",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "ALTER TABLE provider_models ADD COLUMN IF NOT EXISTS messages_via_chat_enabled BOOLEAN NOT NULL DEFAULT FALSE",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "ALTER TABLE provider_models ADD COLUMN IF NOT EXISTS messages_via_responses_enabled BOOLEAN NOT NULL DEFAULT FALSE",
    )
    .execute(pool)
    .await?;
    sqlx::query("ALTER TABLE request_logs ADD COLUMN IF NOT EXISTS upstream_api_format TEXT")
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(test)]
#[expect(
    clippy::items_after_test_module,
    reason = "legacy db helpers are kept near related SQL sections; tests predate later helper additions"
)]
mod tests {
    use super::*;

    async fn sqlite_memory_db() -> Database {
        let db = Database::connect("sqlite::memory:", 1)
            .await
            .expect("connect sqlite memory db");
        db.migrate().await.expect("migrate sqlite memory db");
        db
    }

    #[tokio::test]
    async fn provider_request_overrides_should_round_trip_through_sqlite() {
        let db = sqlite_memory_db().await;
        let overrides: RequestOverrides = serde_json::from_value(serde_json::json!({
            "headers": [{
                "scope": "all",
                "operation": "set",
                "name": "x-codex-window-id",
                "value": "{{request_id}}"
            }],
            "body": [{
                "scope": "responses",
                "operation": "set",
                "path": "client_metadata.x-codex-window-id",
                "value": "{{request_id}}"
            }]
        }))
        .expect("request overrides");
        let provider_id = db
            .insert_upstream_provider(
                "provider-a",
                "openai_compatible_responses",
                true,
                100,
                1,
                true,
                false,
                &[],
                &overrides,
                "round_robin",
                2,
                None,
                true,
                3,
                30_000,
                2,
                1,
            )
            .await
            .expect("insert provider");

        let mut provider = db
            .list_upstream_providers()
            .await
            .expect("list providers")
            .into_iter()
            .find(|provider| provider.id == provider_id)
            .expect("provider");
        assert_eq!(provider.request_overrides, overrides);

        provider.request_overrides.headers[0].value = "updated".to_string();
        db.update_upstream_provider(&provider, 2)
            .await
            .expect("update provider");
        let updated = db
            .list_upstream_providers()
            .await
            .expect("list updated providers")
            .into_iter()
            .find(|provider| provider.id == provider_id)
            .expect("updated provider");
        assert_eq!(
            updated.request_overrides.headers[0].value.as_str(),
            "updated"
        );
    }

    fn stats_event(id: &str, time_ms: i64, http_status: Option<i32>) -> StatsEventRow {
        StatsEventRow {
            id: id.to_string(),
            time_ms,
            api_key_id: 1,
            provider_id: Some(2),
            endpoint_id: Some(3),
            upstream_key_id: Some(4),
            api_format: "chat_completions".to_string(),
            model: Some("model-a".to_string()),
            http_status,
            error_type: None,
            input_tokens: 10,
            output_tokens: 2,
            cache_read_input_tokens: 3,
            cache_creation_input_tokens: 5,
            reasoning_output_tokens: 1,
            usage_observed: true,
            price_version_id: Some(7),
            price_tier_index: Some(1),
            duration_ms: Some(750),
            created_at_ms: time_ms,
        }
    }

    #[tokio::test]
    async fn migrate_sqlite_should_be_idempotent_with_pricing_references() {
        let db = sqlite_memory_db().await;
        db.migrate().await.expect("second migrate");

        let Database::Sqlite(pool) = db else {
            panic!("expected sqlite db");
        };

        assert!(
            sqlite_column_exists(&pool, "request_logs", "reasoning_output_tokens")
                .await
                .expect("request_logs reasoning column")
        );
        assert!(
            sqlite_column_exists(&pool, "request_logs", "usage_observed")
                .await
                .expect("request_logs usage observed column")
        );
        assert!(
            sqlite_column_exists(&pool, "request_logs", "span_kind")
                .await
                .expect("request_logs span kind column")
        );
        assert!(
            sqlite_column_exists(&pool, "request_logs", "transport")
                .await
                .expect("request_logs transport column")
        );
        assert!(
            sqlite_column_exists(&pool, "request_logs", "parent_id")
                .await
                .expect("request_logs parent column")
        );
        assert!(
            sqlite_column_exists(&pool, "request_logs", "ws_session_id")
                .await
                .expect("request_logs ws session column")
        );
        assert!(
            sqlite_column_exists(&pool, "upstream_providers", "beta_features")
                .await
                .expect("provider beta features column")
        );
        assert!(
            sqlite_column_exists(&pool, "stats_daily", "reasoning_output_tokens")
                .await
                .expect("stats_daily reasoning column")
        );
        assert!(
            sqlite_column_exists(&pool, "stats_daily", "usage_observed_requests")
                .await
                .expect("stats_daily usage observed column")
        );
        assert!(
            sqlite_column_exists(&pool, "request_logs", "price_version_id")
                .await
                .expect("request_logs price version column")
        );
        assert!(
            !sqlite_column_exists(&pool, "request_logs", "cost_total_usd")
                .await
                .expect("request_logs cost column")
        );

        sqlx::query(
            r#"
INSERT INTO request_logs (
  id, time_ms, api_key_id, api_format,
  input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
  price_version_id, price_tier_index, created_at_ms
) VALUES (
  'log_default', 1, 1, 'chat_completions',
  0, 0, 0, 0,
  17, 2, 1
)
"#,
        )
        .execute(&pool)
        .await
        .expect("insert old request log shape");
        let log_row = sqlx::query(
            "SELECT reasoning_output_tokens, usage_observed, price_version_id, price_tier_index, span_kind, transport, parent_id, ws_session_id FROM request_logs WHERE id = 'log_default'",
        )
        .fetch_one(&pool)
        .await
        .expect("select request log defaults");
        assert_eq!(log_row.get::<i64, _>("reasoning_output_tokens"), 0);
        assert_eq!(log_row.get::<i64, _>("usage_observed"), 0);
        assert_eq!(log_row.get::<Option<i64>, _>("price_version_id"), Some(17));
        assert_eq!(log_row.get::<Option<i32>, _>("price_tier_index"), Some(2));
        assert_eq!(log_row.get::<String, _>("span_kind"), "request");
        assert_eq!(log_row.get::<String, _>("transport"), "http");
        assert_eq!(log_row.get::<Option<String>, _>("parent_id"), None);
        assert_eq!(log_row.get::<Option<String>, _>("ws_session_id"), None);

        sqlx::query(
            r#"
INSERT INTO stats_daily (
  date, api_key_id, request_success, request_failed,
  input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens,
  wait_time_ms, updated_at_ms
) VALUES (
  '20260514', 0, 1, 0,
  0, 0, 0, 0,
  0, 1
)
"#,
        )
        .execute(&pool)
        .await
        .expect("insert old stats_daily shape");
        let stats_row = sqlx::query(
            "SELECT reasoning_output_tokens, usage_observed_requests FROM stats_daily WHERE date = '20260514' AND api_key_id = 0",
        )
        .fetch_one(&pool)
        .await
        .expect("select stats defaults");
        assert_eq!(stats_row.get::<i64, _>("reasoning_output_tokens"), 0);
        assert_eq!(stats_row.get::<i64, _>("usage_observed_requests"), 0);
    }

    #[tokio::test]
    async fn migrate_sqlite_should_activate_only_latest_price_per_scope() {
        let db = Database::connect("sqlite::memory:", 1)
            .await
            .expect("connect legacy sqlite memory db");
        let Database::Sqlite(pool) = &db else {
            panic!("expected sqlite db");
        };
        sqlx::query(
            r#"
CREATE TABLE model_prices (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  provider_id INTEGER,
  model_name TEXT NOT NULL,
  price_data_json TEXT NOT NULL,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL
)
"#,
        )
        .execute(pool)
        .await
        .expect("create legacy model prices");
        let price_data = r#"{
          "schema_version": 2,
          "unit": "usd_per_million_tokens",
          "base": { "input": "1", "output": "2", "cache_read": "0", "cache_write": "0" },
          "tiers": []
        }"#;
        for (provider_id, created_at_ms) in [(None, 100_i64), (None, 200), (Some(7), 150)] {
            sqlx::query(
                "INSERT INTO model_prices (provider_id, model_name, price_data_json, created_at_ms, updated_at_ms) VALUES (?, 'model-a', ?, ?, ?)",
            )
            .bind(provider_id)
            .bind(price_data)
            .bind(created_at_ms)
            .bind(created_at_ms)
            .execute(pool)
            .await
            .expect("insert legacy price version");
        }

        db.migrate().await.expect("migrate legacy price versions");

        let active_ids = sqlx::query("SELECT id FROM model_prices WHERE active != 0 ORDER BY id")
            .fetch_all(pool)
            .await
            .expect("load active prices")
            .into_iter()
            .map(|row| row.get::<i64, _>("id"))
            .collect::<Vec<_>>();
        assert_eq!(active_ids, vec![2, 3]);
    }

    #[tokio::test]
    async fn migrate_sqlite_should_add_span_columns_before_parent_index() {
        let db = Database::connect("sqlite::memory:", 1)
            .await
            .expect("connect sqlite memory db");
        let Database::Sqlite(pool) = db else {
            panic!("expected sqlite db");
        };

        sqlx::query(
            r#"
CREATE TABLE request_logs (
  id TEXT PRIMARY KEY,
  time_ms INTEGER NOT NULL,
  api_key_id INTEGER NOT NULL,
  provider_id INTEGER,
  endpoint_id INTEGER,
  upstream_key_id INTEGER,
  api_format TEXT NOT NULL,
  model TEXT,
  http_status INTEGER,
  error_type TEXT,
  error_message TEXT,
  input_tokens INTEGER NOT NULL,
  output_tokens INTEGER NOT NULL,
  cache_read_input_tokens INTEGER NOT NULL,
  cache_creation_input_tokens INTEGER NOT NULL,
  reasoning_output_tokens INTEGER NOT NULL DEFAULT 0,
  usage_observed INTEGER NOT NULL DEFAULT 0,
  cost_in_usd TEXT NOT NULL,
  cost_out_usd TEXT NOT NULL,
  cost_total_usd TEXT NOT NULL,
  t_stream_ms INTEGER,
  t_first_byte_ms INTEGER,
  t_first_token_ms INTEGER,
  duration_ms INTEGER,
  created_at_ms INTEGER NOT NULL
);
"#,
        )
        .execute(&pool)
        .await
        .expect("create old request logs table");

        migrate_sqlite(&pool)
            .await
            .expect("migrate old sqlite schema");

        assert!(
            sqlite_column_exists(&pool, "request_logs", "parent_id")
                .await
                .expect("request logs parent column")
        );
        assert!(
            sqlite_column_exists(&pool, "request_logs", "price_version_id")
                .await
                .expect("request logs price version column")
        );
        assert!(
            !sqlite_column_exists(&pool, "request_logs", "cost_total_usd")
                .await
                .expect("request logs cost column")
        );
        let index_row = sqlx::query(
            "SELECT name FROM sqlite_master WHERE type = 'index' AND name = 'idx_request_logs_parent_time'",
        )
        .fetch_optional(&pool)
        .await
        .expect("query parent index");
        assert!(index_row.is_some());
    }

    #[tokio::test]
    async fn migrate_sqlite_should_remove_persisted_costs_and_keep_usage() {
        let db = Database::connect("sqlite::memory:", 1)
            .await
            .expect("connect sqlite memory db");
        let Database::Sqlite(pool) = &db else {
            panic!("expected sqlite db");
        };
        sqlx::query(
            r#"
CREATE TABLE stats_daily (
  date TEXT NOT NULL, api_key_id INTEGER NOT NULL,
  request_success INTEGER NOT NULL, request_failed INTEGER NOT NULL,
  input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL,
  cache_read_input_tokens INTEGER NOT NULL, cache_creation_input_tokens INTEGER NOT NULL,
  reasoning_output_tokens INTEGER NOT NULL DEFAULT 0,
  usage_observed_requests INTEGER NOT NULL DEFAULT 0,
  cost_in_usd TEXT NOT NULL, cost_out_usd TEXT NOT NULL, cost_total_usd TEXT NOT NULL,
  wait_time_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL,
  PRIMARY KEY(date, api_key_id)
)
"#,
        )
        .execute(pool)
        .await
        .expect("create old stats_daily");
        sqlx::query(
            "INSERT INTO stats_daily VALUES ('20260710', 1, 1, 0, 10, 2, 3, 4, 1, 1, '1', '2', '3', 25, 99)",
        )
        .execute(pool)
        .await
        .expect("insert old stats_daily");
        sqlx::query(
            r#"
CREATE TABLE stats_hourly (
  bucket_ms INTEGER NOT NULL, api_key_id INTEGER NOT NULL,
  provider_id INTEGER NOT NULL, endpoint_id INTEGER NOT NULL, upstream_key_id INTEGER NOT NULL,
  api_format TEXT NOT NULL, model TEXT NOT NULL,
  request_success INTEGER NOT NULL, request_failed INTEGER NOT NULL,
  input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL,
  cache_read_input_tokens INTEGER NOT NULL, cache_creation_input_tokens INTEGER NOT NULL,
  reasoning_output_tokens INTEGER NOT NULL, usage_observed_requests INTEGER NOT NULL,
  cost_in_usd TEXT NOT NULL, cost_out_usd TEXT NOT NULL, cost_total_usd TEXT NOT NULL,
  wait_time_ms INTEGER NOT NULL,
  latency_lt_500ms INTEGER NOT NULL, latency_lt_1000ms INTEGER NOT NULL,
  latency_lt_2000ms INTEGER NOT NULL, latency_lt_5000ms INTEGER NOT NULL,
  latency_lt_15000ms INTEGER NOT NULL, latency_gte_15000ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  PRIMARY KEY(bucket_ms, api_key_id, provider_id, endpoint_id, upstream_key_id, api_format, model)
)
"#,
        )
        .execute(pool)
        .await
        .expect("create old stats_hourly");
        sqlx::query(
            "INSERT INTO stats_hourly VALUES (1000, 1, 2, 3, 4, 'responses', 'model-a', 1, 0, 10, 2, 3, 4, 1, 1, '1', '2', '3', 25, 1, 0, 0, 0, 0, 0, 99)",
        )
        .execute(pool)
        .await
        .expect("insert old stats_hourly");
        sqlx::query(
            r#"
CREATE TABLE stats_events (
  id TEXT PRIMARY KEY, time_ms INTEGER NOT NULL, api_key_id INTEGER NOT NULL,
  provider_id INTEGER, endpoint_id INTEGER, upstream_key_id INTEGER,
  api_format TEXT NOT NULL, model TEXT, http_status INTEGER, error_type TEXT,
  input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL,
  cache_read_input_tokens INTEGER NOT NULL, cache_creation_input_tokens INTEGER NOT NULL,
  reasoning_output_tokens INTEGER NOT NULL DEFAULT 0,
  usage_observed INTEGER NOT NULL DEFAULT 0,
  cost_total_usd TEXT NOT NULL, duration_ms INTEGER, created_at_ms INTEGER NOT NULL
)
"#,
        )
        .execute(pool)
        .await
        .expect("create old stats_events");
        sqlx::query(
            "INSERT INTO stats_events VALUES ('event-a', 1000, 1, 2, 3, 4, 'responses', 'model-a', 200, NULL, 10, 2, 3, 4, 1, 1, '3', 25, 99)",
        )
        .execute(pool)
        .await
        .expect("insert old stats_events");

        db.migrate().await.expect("migrate old pricing schema");
        db.migrate().await.expect("repeat pricing migration");

        for table in ["stats_daily", "stats_hourly", "stats_events"] {
            assert!(
                !sqlite_column_exists(pool, table, "cost_total_usd")
                    .await
                    .expect("inspect migrated table")
            );
        }
        let hourly = sqlx::query(
            "SELECT input_tokens, price_version_id, price_tier_index FROM stats_hourly",
        )
        .fetch_one(pool)
        .await
        .expect("read migrated hourly row");
        assert_eq!(hourly.get::<i64, _>("input_tokens"), 10);
        assert_eq!(hourly.get::<i64, _>("price_version_id"), 0);
        assert_eq!(hourly.get::<i32, _>("price_tier_index"), -1);
        let event = sqlx::query(
            "SELECT input_tokens, price_version_id, price_tier_index FROM stats_events",
        )
        .fetch_one(pool)
        .await
        .expect("read migrated event row");
        assert_eq!(event.get::<i64, _>("input_tokens"), 10);
        assert_eq!(event.get::<Option<i64>, _>("price_version_id"), None);
        assert_eq!(event.get::<Option<i32>, _>("price_tier_index"), None);
    }

    async fn verify_stats_series(db: &Database) -> Vec<(i64, StatsOverviewAggRow)> {
        let midnight = 1_787_068_800_000;
        let hour = 3_600_000;
        let mut missing = stats_event("series-missing", midnight, Some(400));
        missing.usage_observed = false;
        missing.input_tokens = 0;
        missing.output_tokens = 0;
        missing.cache_read_input_tokens = 0;
        missing.cache_creation_input_tokens = 0;
        missing.reasoning_output_tokens = 0;
        let mut zero = missing.clone();
        zero.id = "series-zero".into();
        zero.time_ms = midnight + 2 * hour;
        zero.http_status = Some(200);
        zero.usage_observed = true;
        db.insert_stats_events(&[
            stats_event("series-before", midnight - hour - 1, Some(200)),
            stats_event("series-from", midnight - hour, Some(200)),
            missing,
            zero,
            stats_event("series-to", midnight + 3 * hour, Some(502)),
            stats_event("series-after", midnight + 3 * hour + 1, Some(200)),
        ])
        .await
        .expect("insert series fixtures");
        let hourly = db
            .aggregate_stats_series(midnight - hour, midnight + 3 * hour, hour)
            .await
            .expect("hourly series");
        assert_eq!(
            hourly.iter().map(|(time, _)| *time).collect::<Vec<_>>(),
            vec![
                midnight - hour,
                midnight,
                midnight + 2 * hour,
                midnight + 3 * hour
            ]
        );
        assert_eq!(hourly[1].1.usage_observed_requests, 0);
        assert_eq!(hourly[2].1.usage_observed_requests, 1);
        let summary = db
            .aggregate_stats_events_range(midnight - hour, midnight + 3 * hour)
            .await
            .expect("summary");
        let mut sum = StatsOverviewAggRow::default();
        for (_, bucket) in &hourly {
            sum.accumulate(bucket);
        }
        assert_eq!(sum, summary);
        let daily = db
            .aggregate_stats_series(midnight - hour, midnight + 3 * hour, 24 * hour)
            .await
            .expect("daily series");
        assert_eq!(
            daily.iter().map(|(time, _)| *time).collect::<Vec<_>>(),
            vec![midnight - 24 * hour, midnight]
        );
        let mut day_sum = StatsOverviewAggRow::default();
        for (_, bucket) in &daily {
            day_sum.accumulate(bucket);
        }
        assert_eq!(day_sum, summary);
        assert!(
            db.aggregate_stats_series(midnight + 4 * hour, midnight + 5 * hour, hour)
                .await
                .expect("empty series")
                .is_empty()
        );
        hourly
    }

    #[tokio::test]
    async fn stats_series_respects_beijing_boundaries_missing_usage_and_summary() {
        verify_stats_series(&sqlite_memory_db().await).await;
    }

    #[tokio::test]
    #[ignore = "requires an isolated TEST_POSTGRES_DSN database"]
    async fn postgres_stats_series_matches_sqlite() {
        let dsn = std::env::var("TEST_POSTGRES_DSN").expect("isolated PostgreSQL DSN");
        let postgres = Database::connect(&dsn, 2)
            .await
            .expect("connect PostgreSQL");
        postgres.migrate().await.expect("migrate isolated database");
        let sqlite = sqlite_memory_db().await;
        assert_eq!(
            verify_stats_series(&postgres).await,
            verify_stats_series(&sqlite).await
        );
    }

    #[tokio::test]
    async fn aggregate_stats_events_range_should_include_only_exact_window_boundaries() {
        let db = sqlite_memory_db().await;
        db.insert_stats_events(&[
            stats_event("before", 999, Some(200)),
            stats_event("from", 1_000, Some(200)),
            stats_event("to", 2_000, Some(500)),
            stats_event("after", 2_001, Some(200)),
        ])
        .await
        .expect("insert stats events");

        let agg = db
            .aggregate_stats_events_range(1_000, 2_000)
            .await
            .expect("aggregate stats events");

        assert_eq!(agg.request_success, 1);
        assert_eq!(agg.request_failed, 1);
        assert_eq!(agg.input_tokens, 20);
        assert_eq!(agg.output_tokens, 4);
        assert_eq!(agg.cache_read_input_tokens, 6);
        assert_eq!(agg.cache_creation_input_tokens, 10);
        assert_eq!(agg.reasoning_output_tokens, 2);
        assert_eq!(agg.usage_observed_requests, 2);
        assert_eq!(agg.wait_time_ms, 1_500);
        assert_eq!(agg.latency_lt_1000ms, 2);
    }

    fn stats_hourly_row(
        provider_id: i64,
        model: &str,
        time_ms: i64,
        price_version_id: i64,
        price_tier_index: i32,
    ) -> StatsHourlyRow {
        StatsHourlyRow {
            bucket_ms: time_ms,
            api_key_id: 1,
            provider_id,
            endpoint_id: provider_id * 10,
            upstream_key_id: provider_id * 100,
            api_format: "responses".to_string(),
            model: model.to_string(),
            price_version_id,
            price_tier_index,
            request_success: 1,
            request_failed: 0,
            input_tokens: 10,
            output_tokens: 2,
            cache_read_input_tokens: 3,
            cache_creation_input_tokens: 4,
            reasoning_output_tokens: 1,
            usage_observed_requests: 1,
            wait_time_ms: 500,
            latency_lt_500ms: 1,
            latency_lt_1000ms: 0,
            latency_lt_2000ms: 0,
            latency_lt_5000ms: 0,
            latency_lt_15000ms: 0,
            latency_gte_15000ms: 0,
            updated_at_ms: time_ms,
        }
    }

    #[tokio::test]
    async fn aggregate_stats_usage_breakdown_should_group_events_by_model_and_provider() {
        let db = sqlite_memory_db().await;
        let mut events = vec![
            stats_event("a1", 1_000, Some(200)),
            stats_event("a2", 1_500, Some(200)),
            stats_event("b1", 2_000, Some(200)),
            stats_event("unobserved", 1_600, Some(200)),
            stats_event("before", 999, Some(200)),
            stats_event("after", 2_001, Some(200)),
        ];
        events[2].provider_id = Some(3);
        events[2].model = Some("model-b".to_string());
        events[2].price_version_id = None;
        events[2].price_tier_index = None;
        events[3].usage_observed = false;
        db.insert_stats_events(&events)
            .await
            .expect("insert stats events");

        let rows = db
            .aggregate_stats_usage_breakdown(1_000, 2_000, false)
            .await
            .expect("usage breakdown");
        assert_eq!(rows.len(), 2);
        let model_a = rows
            .iter()
            .find(|row| row.model.as_deref() == Some("model-a"))
            .expect("model-a");
        assert_eq!(model_a.provider_id, Some(2));
        assert_eq!(model_a.request_count, 2);
        assert_eq!(model_a.input_tokens, 20);
        assert_eq!(model_a.price_version_id, Some(7));
        let serialized = serde_json::to_value(model_a).expect("serialize breakdown row");
        assert_eq!(serialized["tier_index"], 1);
        assert!(serialized.get("price_tier_index").is_none());
        let model_b = rows
            .iter()
            .find(|row| row.model.as_deref() == Some("model-b"))
            .expect("model-b");
        assert_eq!(model_b.provider_id, Some(3));
        assert_eq!(model_b.request_count, 1);
        assert_eq!(model_b.price_version_id, None);
        assert_eq!(model_b.price_tier_index, None);

        let all_rows = db
            .aggregate_stats_usage_breakdown(1_000, 2_000, true)
            .await
            .expect("usage breakdown including missing usage");
        assert_eq!(all_rows.len(), 3);
        let unobserved = all_rows
            .iter()
            .find(|row| !row.usage_observed)
            .expect("unobserved row");
        assert_eq!(unobserved.request_count, 1);
        assert_eq!(unobserved.failed_requests, 0);
    }

    #[tokio::test]
    async fn aggregate_stats_provider_usage_totals_should_sum_all_hourly_buckets() {
        let db = sqlite_memory_db().await;
        db.upsert_stats_hourly(&[
            stats_hourly_row(2, "model-a", 1_000, 7, 1),
            stats_hourly_row(2, "model-a", 1_500, 7, 1),
            stats_hourly_row(3, "model-b", 2_000, 0, -1),
            stats_hourly_row(3, "model-b", 2_001, 0, -1),
            stats_hourly_row(3, "outside", 999, 0, -1),
            stats_hourly_row(3, "outside", 2_001, 0, -1),
        ])
        .await
        .expect("insert hourly stats");

        let totals = db
            .aggregate_stats_provider_usage_totals()
            .await
            .expect("provider totals");
        let provider_2 = totals
            .iter()
            .find(|row| row.provider_id == 2)
            .expect("provider 2 totals");
        assert_eq!(provider_2.request_count, 2);
        assert_eq!(provider_2.total_tokens, 38);
        let provider_3 = totals
            .iter()
            .find(|row| row.provider_id == 3)
            .expect("provider 3 totals");
        assert_eq!(provider_3.request_count, 4);

        let key_totals = db
            .aggregate_stats_upstream_key_usage_totals(2)
            .await
            .expect("upstream key totals");
        assert_eq!(key_totals.len(), 1);
        assert_eq!(key_totals[0].upstream_key_id, 200);
        assert_eq!(key_totals[0].request_success, 2);
        assert_eq!(key_totals[0].request_failed, 0);
        assert_eq!(key_totals[0].total_tokens, 38);
        assert_eq!(key_totals[0].last_bucket_ms, Some(1_500));
    }

    #[tokio::test]
    async fn aggregate_pricing_usage_groups_should_group_by_version_and_tier() {
        let db = sqlite_memory_db().await;
        let mut unpriced = stats_event("unpriced", 1_500, Some(200));
        unpriced.price_version_id = None;
        unpriced.price_tier_index = None;
        db.insert_stats_events(&[
            stats_event("priced-a", 1_000, Some(200)),
            stats_event("priced-b", 2_000, Some(200)),
            unpriced,
        ])
        .await
        .expect("insert pricing events");

        let groups = db
            .aggregate_pricing_usage_groups(1_000, 2_000)
            .await
            .expect("aggregate pricing groups");

        assert_eq!(groups.len(), 2);
        let priced = groups
            .iter()
            .find(|group| group.price_version_id == Some(7))
            .expect("priced group");
        assert_eq!(priced.price_tier_index, Some(1));
        assert_eq!(priced.request_count, 2);
        assert_eq!(priced.input_tokens, 20);
    }

    #[tokio::test]
    async fn model_price_update_should_switch_active_version_and_keep_old_card() {
        let db = sqlite_memory_db().await;
        let first = r#"{
          "schema_version": 2,
          "unit": "usd_per_million_tokens",
          "base": { "input": "1", "output": "2", "cache_read": "0", "cache_write": "0" },
          "tiers": []
        }"#;
        let second = r#"{
          "schema_version": 2,
          "unit": "usd_per_million_tokens",
          "base": { "input": "3", "output": "4", "cache_read": "0", "cache_write": "0" },
          "tiers": []
        }"#;
        let first_id = db
            .insert_model_price(None, "model-a", first, 100)
            .await
            .expect("insert first price");
        let second_id = db
            .update_model_price(first_id, second, 200)
            .await
            .expect("update active price")
            .expect("new active price id");

        let active = db
            .list_latest_model_prices()
            .await
            .expect("list active prices");
        assert_eq!(
            active.iter().map(|price| price.id).collect::<Vec<_>>(),
            vec![second_id]
        );

        let retained = db
            .list_price_versions(&[first_id, second_id])
            .await
            .expect("load retained versions");
        assert_eq!(retained.len(), 2);
    }

    #[tokio::test]
    async fn model_price_deactivation_should_hide_active_mapping_and_keep_history() {
        let db = sqlite_memory_db().await;
        let price_data = r#"{
          "schema_version": 2,
          "unit": "usd_per_million_tokens",
          "base": { "input": "1", "output": "2", "cache_read": "0", "cache_write": "0" },
          "tiers": []
        }"#;
        let price_id = db
            .insert_model_price(Some(7), "model-a", price_data, 100)
            .await
            .expect("insert active price");
        let deactivated = db
            .deactivate_model_price(price_id, 200)
            .await
            .expect("deactivate active price")
            .expect("deactivated price");
        assert_eq!(deactivated.id, price_id);
        assert!(
            db.list_latest_model_prices()
                .await
                .expect("list active prices")
                .is_empty()
        );
        assert_eq!(
            db.list_price_versions(&[price_id])
                .await
                .expect("load retained version")
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn pricing_usage_groups_should_separate_missing_rate_token_masks() {
        let db = sqlite_memory_db().await;
        let mut without_cache = stats_event("without-cache", 1_000, Some(200));
        without_cache.price_version_id = Some(7);
        without_cache.price_tier_index = Some(0);
        without_cache.cache_read_input_tokens = 0;
        let mut with_cache = stats_event("with-cache", 1_500, Some(200));
        with_cache.price_version_id = Some(7);
        with_cache.price_tier_index = Some(0);
        with_cache.cache_read_input_tokens = 1;
        db.insert_stats_events(&[without_cache, with_cache])
            .await
            .expect("insert differently covered usage");

        let groups = db
            .aggregate_pricing_usage_groups(1_000, 2_000)
            .await
            .expect("aggregate pricing groups");

        assert_eq!(groups.len(), 2);
    }

    #[tokio::test]
    async fn reconciliation_should_bind_flat_price_to_tier_zero() {
        let db = sqlite_memory_db().await;
        let price_id = db
            .insert_model_price(
                Some(2),
                "model-a",
                r#"{
                  "schema_version": 2,
                  "unit": "usd_per_million_tokens",
                  "base": { "input": "1", "output": "2", "cache_read": "0", "cache_write": "0" },
                  "tiers": []
                }"#,
                900,
            )
            .await
            .expect("insert flat price");
        let price = db
            .list_price_versions(&[price_id])
            .await
            .expect("load flat price")
            .pop()
            .expect("flat price version");
        let mut event = stats_event("flat-price", 1_000, Some(200));
        event.price_version_id = None;
        event.price_tier_index = None;
        db.insert_stats_events(&[event])
            .await
            .expect("insert unpriced event");

        let key = db
            .list_pricing_reconciliation_keys(900, 1_100)
            .await
            .expect("list reconciliation keys")
            .into_iter()
            .find(|key| key.provider_id == Some(2) && key.price_version_id.is_none())
            .expect("flat price reconciliation key");
        let rebound = db
            .rebind_pricing_usage_group(&key, &price, 900, 1_100)
            .await
            .expect("bind flat price");

        assert_eq!(rebound, 1);
        let Database::Sqlite(pool) = &db else {
            panic!("expected sqlite database");
        };
        let row = sqlx::query(
            "SELECT price_version_id, price_tier_index FROM stats_events WHERE id = 'flat-price'",
        )
        .fetch_one(pool)
        .await
        .expect("load flat-price event");
        assert_eq!(
            row.get::<Option<i64>, _>("price_version_id"),
            Some(price_id)
        );
        assert_eq!(row.get::<Option<i32>, _>("price_tier_index"), Some(0));
    }

    #[tokio::test]
    async fn reconciliation_should_rebind_only_matching_unpriceable_usage_masks() {
        let db = sqlite_memory_db().await;
        let partial_price = r#"{
          "schema_version": 2,
          "unit": "usd_per_million_tokens",
          "base": { "input": "1", "output": "2", "cache_read": null, "cache_write": "3" },
          "tiers": []
        }"#;
        let complete_price = r#"{
          "schema_version": 2,
          "unit": "usd_per_million_tokens",
          "base": { "input": "1", "output": "2", "cache_read": "0.5", "cache_write": "3" },
          "tiers": [{
            "over_total_input_tokens": 15,
            "rates": { "input": "2", "output": "4", "cache_read": "1", "cache_write": "6" }
          }]
        }"#;
        let old_price_id = db
            .insert_model_price(Some(2), "model-a", partial_price, 800)
            .await
            .expect("insert partial price version");
        let price_id = db
            .insert_model_price(Some(2), "model-a", complete_price, 900)
            .await
            .expect("insert complete price version");
        let price = db
            .list_price_versions(&[price_id])
            .await
            .expect("load complete price version")
            .pop()
            .expect("complete price version");

        let mut unbound = stats_event("unbound", 1_000, Some(200));
        unbound.price_version_id = None;
        unbound.price_tier_index = None;
        let mut partial_unpriceable = stats_event("partial-unpriceable", 1_500, Some(200));
        partial_unpriceable.price_version_id = Some(old_price_id);
        partial_unpriceable.price_tier_index = Some(0);
        let mut partial_priceable = stats_event("partial-priceable", 1_500, Some(200));
        partial_priceable.cache_read_input_tokens = 0;
        partial_priceable.price_version_id = Some(old_price_id);
        partial_priceable.price_tier_index = Some(0);
        let mut other_provider = stats_event("other-provider", 1_500, Some(200));
        other_provider.provider_id = Some(9);
        other_provider.price_version_id = None;
        other_provider.price_tier_index = None;
        let mut usage_missing = stats_event("usage-missing", 1_500, Some(200));
        usage_missing.usage_observed = false;
        usage_missing.price_version_id = None;
        usage_missing.price_tier_index = None;
        db.insert_stats_events(&[
            unbound,
            partial_unpriceable,
            partial_priceable,
            other_provider,
            usage_missing,
        ])
        .await
        .expect("insert stats events");

        let keys = db
            .list_pricing_reconciliation_keys(1_000, 2_000)
            .await
            .expect("list reconciliation keys");
        let matching_keys = keys
            .iter()
            .filter(|key| {
                key.provider_id == Some(2)
                    && key.model == "model-a"
                    && (key.price_version_id.is_none()
                        || (key.price_version_id == Some(old_price_id)
                            && key.has_cache_read_input_tokens))
            })
            .collect::<Vec<_>>();
        let mut rebound = 0;
        for key in matching_keys {
            rebound += db
                .rebind_pricing_usage_group(key, &price, 1_000, 2_000)
                .await
                .expect("rebind reconciliation group");
        }
        assert_eq!(rebound, 2);

        let Database::Sqlite(pool) = &db else {
            panic!("expected sqlite db");
        };
        let rows = sqlx::query(
            "SELECT id, price_version_id, price_tier_index FROM stats_events ORDER BY id",
        )
        .fetch_all(pool)
        .await
        .expect("load rebound stats events");
        let pricing_by_id = rows
            .into_iter()
            .map(|row| {
                (
                    row.get::<String, _>("id"),
                    (
                        row.get::<Option<i64>, _>("price_version_id"),
                        row.get::<Option<i32>, _>("price_tier_index"),
                    ),
                )
            })
            .collect::<HashMap<_, _>>();
        assert_eq!(pricing_by_id["unbound"], (Some(price_id), Some(1)));
        assert_eq!(
            pricing_by_id["partial-unpriceable"],
            (Some(price_id), Some(1))
        );
        assert_eq!(
            pricing_by_id["partial-priceable"],
            (Some(old_price_id), Some(0))
        );
        assert_eq!(pricing_by_id["other-provider"], (None, None));
        assert_eq!(pricing_by_id["usage-missing"], (None, None));
    }

    #[tokio::test]
    async fn provider_groups_should_assign_defaults_and_protect_non_empty_groups() {
        let db = sqlite_memory_db().await;
        let provider_id = db
            .insert_upstream_provider(
                "provider-a",
                "openai",
                true,
                100,
                1,
                true,
                false,
                &[],
                &RequestOverrides::default(),
                "round_robin",
                2,
                None,
                true,
                3,
                30_000,
                2,
                1,
            )
            .await
            .expect("insert provider");
        let api_key_id = db
            .insert_api_key(
                "hash-a",
                &super::ApiKeySettings {
                    name: "key-a",
                    enabled: true,
                    log_enabled: true,
                    ..Default::default()
                },
                1,
            )
            .await
            .expect("insert api key");

        db.migrate().await.expect("rerun default-group migration");
        let groups = db.list_provider_groups().await.expect("list groups");
        let default_group = groups
            .iter()
            .find(|group| group.is_default)
            .expect("default group");
        assert_eq!(default_group.provider_count, 1);
        assert_eq!(default_group.api_key_count, 1);
        assert!(
            !db.delete_provider_group(default_group.id)
                .await
                .expect("protect default group")
        );

        let custom_id = db
            .insert_provider_group("Production", "production", 2)
            .await
            .expect("insert custom group");
        assert!(
            db.update_provider_group(custom_id, "Primary", "primary", 3)
                .await
                .expect("rename custom group")
        );
        db.replace_provider_group_memberships(provider_id, &[(custom_id, Some(5))], 4)
            .await
            .expect("assign provider group");
        db.replace_api_key_provider_groups(api_key_id, &[custom_id], 4)
            .await
            .expect("assign api key group");
        assert!(
            !db.delete_provider_group(custom_id)
                .await
                .expect("protect used custom group")
        );

        let memberships = db
            .list_provider_group_memberships()
            .await
            .expect("list memberships");
        assert_eq!(memberships[&provider_id][0].priority_override, Some(5));
        let auth = db
            .find_api_key_by_hash("hash-a")
            .await
            .expect("find api key")
            .expect("api key");
        assert_eq!(auth.provider_groups[0].id, custom_id);
    }

    #[tokio::test]
    async fn api_key_lookup_should_load_only_the_target_keys_provider_groups() {
        let db = sqlite_memory_db().await;
        let key_a = db
            .insert_api_key(
                "hash-a",
                &super::ApiKeySettings {
                    name: "key-a",
                    enabled: true,
                    log_enabled: true,
                    ..Default::default()
                },
                1,
            )
            .await
            .expect("insert key a");
        let key_b = db
            .insert_api_key(
                "hash-b",
                &super::ApiKeySettings {
                    name: "key-b",
                    enabled: true,
                    log_enabled: true,
                    ..Default::default()
                },
                1,
            )
            .await
            .expect("insert key b");
        let group_a = db
            .insert_provider_group("Group A", "group-a", 1)
            .await
            .expect("insert group a");
        let group_b = db
            .insert_provider_group("Group B", "group-b", 1)
            .await
            .expect("insert group b");
        db.replace_api_key_provider_groups(key_a, &[group_a], 2)
            .await
            .expect("assign group a");
        db.replace_api_key_provider_groups(key_b, &[group_b], 2)
            .await
            .expect("assign group b");

        let by_hash = db
            .find_api_key_by_hash("hash-a")
            .await
            .expect("find key a")
            .expect("key a");
        let by_id = db
            .find_api_key_by_id(key_b)
            .await
            .expect("find key b")
            .expect("key b");

        assert_eq!(
            by_hash
                .provider_groups
                .iter()
                .map(|group| group.id)
                .collect::<Vec<_>>(),
            vec![group_a],
        );
        assert_eq!(
            by_id
                .provider_groups
                .iter()
                .map(|group| group.id)
                .collect::<Vec<_>>(),
            vec![group_b],
        );
    }

    #[tokio::test]
    #[ignore = "requires an isolated TEST_POSTGRES_DSN database"]
    async fn postgres_service_tiers_migrate_legacy_rows_and_round_trip() {
        let dsn = std::env::var("TEST_POSTGRES_DSN").expect("isolated PostgreSQL DSN");
        let db = Database::connect(&dsn, 2)
            .await
            .expect("connect PostgreSQL");
        db.migrate().await.expect("initialize PostgreSQL");
        let Database::Postgres(pool) = &db else {
            panic!("expected PostgreSQL");
        };
        for field in [
            "requested_service_tier",
            "upstream_service_tier",
            "service_tier",
            "ttft_source",
            "requested_reasoning_effort",
            "upstream_reasoning_effort",
        ] {
            sqlx::query(&format!("ALTER TABLE request_logs DROP COLUMN {field}"))
                .execute(pool)
                .await
                .expect("simulate legacy schema");
        }
        sqlx::query("INSERT INTO request_logs (id,time_ms,api_key_id,api_format,input_tokens,output_tokens,cache_read_input_tokens,cache_creation_input_tokens,created_at_ms) VALUES ('legacy-tier',1,1,'responses',0,0,0,0,1)")
            .execute(pool).await.expect("legacy log");
        db.migrate().await.expect("upgrade legacy PostgreSQL");
        db.migrate().await.expect("idempotent PostgreSQL upgrade");
        let mut row = db
            .list_request_logs_before(2, 10)
            .await
            .expect("legacy query")
            .remove(0);
        assert!(
            row.requested_service_tier.is_none()
                && row.upstream_service_tier.is_none()
                && row.service_tier.is_none()
        );
        assert!(
            row.ttft_source.is_none()
                && row.requested_reasoning_effort.is_none()
                && row.upstream_reasoning_effort.is_none()
        );
        row.ttft_source = Some("delta".into());
        row.requested_reasoning_effort = Some("xhigh".into());
        row.upstream_reasoning_effort = Some("high".into());
        row.id = "new-tier".into();
        row.requested_service_tier = Some("fast".into());
        row.upstream_service_tier = Some("priority".into());
        row.service_tier = Some("default".into());
        db.insert_request_logs(&[row])
            .await
            .expect("insert tier log");
        let rows = db
            .list_request_logs(1, 20, &RequestLogFilter::default())
            .await
            .expect("query logs");
        let row = rows
            .iter()
            .find(|row| row.id == "new-tier")
            .expect("new log");
        assert_eq!(row.service_tier.as_deref(), Some("default"));
        let archive = serde_json::to_value(row).expect("archive JSON");
        assert_eq!(archive["requested_service_tier"], "fast");
        assert_eq!(archive["upstream_service_tier"], "priority");
        assert_eq!(archive["ttft_source"], "delta");
        assert_eq!(archive["requested_reasoning_effort"], "xhigh");
        assert_eq!(archive["upstream_reasoning_effort"], "high");
    }

    #[tokio::test]
    async fn log_metrics_migrate_existing_sqlite_rows_without_inventing_values() {
        let db = sqlite_memory_db().await;
        let Database::Sqlite(pool) = &db else {
            panic!("expected SQLite")
        };
        for field in [
            "ttft_source",
            "requested_reasoning_effort",
            "upstream_reasoning_effort",
        ] {
            sqlx::query(&format!("ALTER TABLE request_logs DROP COLUMN {field}"))
                .execute(pool)
                .await
                .expect("legacy schema");
        }
        sqlx::query("INSERT INTO request_logs (id,time_ms,api_key_id,api_format,input_tokens,output_tokens,cache_read_input_tokens,cache_creation_input_tokens,created_at_ms) VALUES ('legacy-metrics',1,1,'responses',0,0,0,0,1)")
            .execute(pool).await.expect("legacy log");
        db.migrate().await.expect("upgrade");
        db.migrate().await.expect("idempotent upgrade");
        let rows = db
            .list_request_logs_before(2, 10)
            .await
            .expect("archive query");
        assert_eq!(rows.len(), 1);
        assert!(rows[0].ttft_source.is_none());
        assert!(rows[0].requested_reasoning_effort.is_none());
        assert!(rows[0].upstream_reasoning_effort.is_none());
        assert!(rows[0].t_first_token_ms.is_none());
    }

    #[tokio::test]
    async fn request_logs_should_round_trip_routing_trace() {
        let db = sqlite_memory_db().await;
        let trace = serde_json::json!({
            "provider_switches": 1,
            "attempts": [{"provider_id": 7, "status": 502}]
        });
        db.insert_request_logs(&[RequestLogRow {
            id: "trace-log".to_string(),
            time_ms: 1,
            api_key_id: 1,
            provider_id: Some(7),
            endpoint_id: Some(8),
            upstream_key_id: Some(9),
            api_format: "responses".to_string(),
            upstream_api_format: Some("chat_completions".to_string()),
            model: Some("model-a".to_string()),
            http_status: Some(200),
            error_type: None,
            error_message: None,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            reasoning_output_tokens: 0,
            usage_observed: false,
            price_version_id: None,
            price_tier_index: None,
            t_stream_ms: Some(1),
            t_first_byte_ms: Some(2),
            t_first_token_ms: Some(3),
            duration_ms: Some(4),
            span_kind: "request".to_string(),
            transport: "http".to_string(),
            parent_id: None,
            ws_session_id: None,
            ttft_source: Some("output_done".into()),
            requested_reasoning_effort: Some("xhigh".into()),
            upstream_reasoning_effort: Some("high".into()),
            requested_service_tier: Some("fast".into()),
            upstream_service_tier: Some("priority".into()),
            service_tier: Some("default".into()),
            routing_trace: Some(trace.clone()),
            created_at_ms: 1,
        }])
        .await
        .expect("insert request log");

        let rows = db
            .list_request_logs_before(2, 10)
            .await
            .expect("list request logs");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].requested_service_tier.as_deref(), Some("fast"));
        assert_eq!(rows[0].upstream_service_tier.as_deref(), Some("priority"));
        assert_eq!(rows[0].service_tier.as_deref(), Some("default"));
        db.migrate().await.expect("repeat migration");
        let queried = db
            .list_request_logs(1, 20, &RequestLogFilter::default())
            .await
            .expect("query logs");
        assert_eq!(queried[0].service_tier.as_deref(), Some("default"));
        let archive = serde_json::to_value(&queried[0]).expect("archive serialization");
        assert_eq!(archive["requested_service_tier"], "fast");
        assert_eq!(archive["ttft_source"], "output_done");
        assert_eq!(archive["requested_reasoning_effort"], "xhigh");
        assert_eq!(archive["upstream_reasoning_effort"], "high");
        assert_eq!(rows[0].upstream_reasoning_effort.as_deref(), Some("high"));
        assert_eq!(rows[0].routing_trace, Some(trace));
        assert_eq!(
            rows[0].upstream_api_format.as_deref(),
            Some("chat_completions")
        );
    }

    #[tokio::test]
    async fn request_logs_status_filter_should_match_http_errors_and_2xx_stream_anomalies() {
        let db = sqlite_memory_db().await;
        let make_log = |id: &str,
                        time_ms: i64,
                        http_status: Option<i32>,
                        error_type: Option<&str>,
                        span_kind: &str| RequestLogRow {
            id: id.to_string(),
            time_ms,
            api_key_id: 1,
            provider_id: Some(7),
            endpoint_id: Some(8),
            upstream_key_id: Some(9),
            api_format: "responses".to_string(),
            upstream_api_format: Some("responses".to_string()),
            model: Some("model-a".to_string()),
            http_status,
            error_type: error_type.map(str::to_string),
            error_message: error_type.map(|kind| format!("detail: {kind}")),
            input_tokens: 10,
            output_tokens: 5,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            reasoning_output_tokens: 0,
            usage_observed: true,
            price_version_id: None,
            price_tier_index: None,
            t_stream_ms: Some(1),
            t_first_byte_ms: Some(2),
            t_first_token_ms: Some(3),
            duration_ms: Some(4),
            span_kind: span_kind.to_string(),
            transport: "http".to_string(),
            parent_id: None,
            ws_session_id: None,
            ttft_source: Some("delta".into()),
            requested_reasoning_effort: None,
            upstream_reasoning_effort: None,
            requested_service_tier: None,
            upstream_service_tier: None,
            service_tier: None,
            routing_trace: None,
            created_at_ms: time_ms,
        };

        db.insert_request_logs(&[
            make_log("ok-200", 1, Some(200), None, "request"),
            make_log("ws-open-101", 2, Some(101), None, "ws_session"),
            make_log(
                "disconnect-200",
                3,
                Some(200),
                Some("client_disconnected"),
                "request",
            ),
            make_log(
                "stream-err-200",
                4,
                Some(200),
                Some("upstream_stream_error"),
                "request",
            ),
            make_log(
                "http-429",
                5,
                Some(429),
                Some("upstream_quota_unavailable"),
                "request",
            ),
            make_log("http-502", 6, Some(502), None, "request"),
            make_log(
                "null-status-err",
                7,
                None,
                Some("upstream_timeout"),
                "request",
            ),
        ])
        .await
        .expect("insert logs");

        let anomalies = db
            .list_request_logs(
                1,
                20,
                &RequestLogFilter {
                    status_filter: Some(RequestLogStatusFilter::Anomaly),
                    ..RequestLogFilter::default()
                },
            )
            .await
            .expect("list anomalies");
        let anomaly_ids = anomalies
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            anomaly_ids,
            vec![
                "null-status-err",
                "http-502",
                "http-429",
                "stream-err-200",
                "disconnect-200",
            ]
        );

        let stream_anomalies = db
            .list_request_logs(
                1,
                20,
                &RequestLogFilter {
                    status_filter: Some(RequestLogStatusFilter::StreamAnomaly2xx),
                    ..RequestLogFilter::default()
                },
            )
            .await
            .expect("list 2xx stream anomalies");
        let stream_ids = stream_anomalies
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(stream_ids, vec!["stream-err-200", "disconnect-200"]);
    }

    #[tokio::test]
    async fn provider_model_sync_should_preserve_configuration_and_mark_missing_models() {
        let db = sqlite_memory_db().await;
        let provider_id = db
            .insert_upstream_provider(
                "provider-a",
                "openai_compatible",
                true,
                100,
                1,
                true,
                false,
                &[],
                &RequestOverrides::default(),
                "round_robin",
                2,
                None,
                true,
                3,
                30_000,
                2,
                1,
            )
            .await
            .expect("insert provider");
        db.upsert_provider_models(
            provider_id,
            &["model-a".to_string(), "model-b".to_string()],
            2,
        )
        .await
        .expect("initial sync");
        let model_a = db
            .list_provider_models_by_provider(provider_id)
            .await
            .expect("list models")
            .into_iter()
            .find(|model| model.upstream_model == "model-a")
            .expect("model-a");
        db.update_provider_model(
            model_a.id,
            ProviderModelPatch {
                alias: Some(Some("alias-a".to_string())),
                enabled: Some(false),
                responses_via_chat_enabled: Some(true),
                messages_via_responses_enabled: Some(true),
                ..ProviderModelPatch::default()
            },
            3,
        )
        .await
        .expect("configure model");

        db.upsert_provider_models(provider_id, &["model-a".to_string()], 4)
            .await
            .expect("second sync");
        let models = db
            .list_provider_models_by_provider(provider_id)
            .await
            .expect("list models after sync");
        let model_a = models
            .iter()
            .find(|model| model.upstream_model == "model-a")
            .expect("model-a after sync");
        let model_b = models
            .iter()
            .find(|model| model.upstream_model == "model-b")
            .expect("model-b after sync");
        assert_eq!(model_a.alias.as_deref(), Some("alias-a"));
        assert!(!model_a.enabled);
        assert!(model_a.available);
        assert!(model_a.responses_via_chat_enabled);
        assert!(!model_b.available);

        // Manually adding models registers new entries without marking existing models unavailable.
        db.add_provider_models(
            provider_id,
            &["gpt-6.3-astra".to_string(), "model-b".to_string()],
            5,
        )
        .await
        .expect("add provider models");
        let after_add = db
            .list_provider_models_by_provider(provider_id)
            .await
            .expect("list after manual add");
        assert!(
            after_add
                .iter()
                .find(|m| m.upstream_model == "gpt-6.3-astra")
                .is_some_and(|m| m.enabled && m.available)
        );
        assert!(
            after_add
                .iter()
                .find(|m| m.upstream_model == "model-a")
                .is_some_and(|m| !m.enabled && m.available)
        );
        assert!(
            after_add
                .iter()
                .find(|m| m.upstream_model == "model-b")
                .is_some_and(|m| m.available)
        );

        // Subsequent provider sync preserves models pinned by enabled upstream_key_models.
        let key_id = db
            .insert_upstream_key(
                "test-master-key",
                provider_id,
                "codex-acct",
                "secret-plaintext",
                true,
                100,
                1,
                6,
            )
            .await
            .expect("insert key");
        assert_eq!(
            db.upstream_key_provider_id(key_id)
                .await
                .expect("key provider"),
            Some(provider_id)
        );
        assert_eq!(
            db.upstream_key_provider_id(999_999)
                .await
                .expect("missing key provider"),
            None
        );
        db.upsert_upstream_key_models(key_id, &["gpt-6.3-astra".to_string()], 7)
            .await
            .expect("pin key model");
        db.upsert_provider_models(provider_id, &["model-a".to_string()], 8)
            .await
            .expect("sync again");
        let after_resync = db
            .list_provider_models_by_provider(provider_id)
            .await
            .expect("list after resync");
        assert!(
            after_resync
                .iter()
                .find(|m| m.upstream_model == "gpt-6.3-astra")
                .is_some_and(|m| m.available),
            "key-pinned model should remain available after sync"
        );
        assert!(
            after_resync
                .iter()
                .find(|m| m.upstream_model == "model-b")
                .is_some_and(|m| !m.available),
            "unpinned vanished model should still become unavailable after sync"
        );
    }

    #[tokio::test]
    async fn console_preferences_should_round_trip() {
        let db = sqlite_memory_db().await;
        db.upsert_console_preference("log_visible_columns", "[\"time\",\"model\"]", 1)
            .await
            .expect("save preference");
        assert_eq!(
            db.get_console_preference("log_visible_columns")
                .await
                .expect("load preference")
                .as_deref(),
            Some("[\"time\",\"model\"]")
        );
    }

    #[tokio::test]
    async fn provider_deletion_should_not_delete_price_versions() {
        let db = sqlite_memory_db().await;
        let provider_id = db
            .insert_upstream_provider(
                "provider-a",
                "openai",
                true,
                1,
                1,
                true,
                false,
                &[],
                &RequestOverrides::default(),
                "round_robin",
                2,
                None,
                true,
                3,
                30_000,
                2,
                1,
            )
            .await
            .expect("insert provider");
        let price_id = db
            .insert_model_price(
                Some(provider_id),
                "model-a",
                r#"{
                  "schema_version": 2,
                  "unit": "usd_per_million_tokens",
                  "base": { "input": "1", "output": "2", "cache_read": null, "cache_write": null },
                  "tiers": []
                }"#,
                2,
            )
            .await
            .expect("insert price version");
        db.delete_upstream_provider(provider_id)
            .await
            .expect("delete provider");

        let versions = db
            .list_price_versions(&[price_id])
            .await
            .expect("load retained price version");

        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].id, price_id);
    }

    #[tokio::test]
    async fn provider_deletion_should_report_missing_provider() {
        let db = sqlite_memory_db().await;

        let deleted = db
            .delete_upstream_provider(404)
            .await
            .expect("delete missing provider");

        assert!(!deleted);
    }

    #[tokio::test]
    async fn provider_deletion_should_cascade_operational_relations() {
        let db = sqlite_memory_db().await;
        let provider_id = db
            .insert_upstream_provider(
                "provider-a",
                "openai",
                true,
                100,
                1,
                true,
                false,
                &[],
                &RequestOverrides::default(),
                "round_robin",
                2,
                None,
                true,
                3,
                30_000,
                2,
                1,
            )
            .await
            .expect("insert provider");
        let Database::Sqlite(pool) = &db else {
            panic!("expected sqlite db");
        };
        sqlx::query(
            "INSERT INTO upstream_endpoints (provider_id, name, base_url, enabled, priority, weight, created_at_ms, updated_at_ms) VALUES (?, 'endpoint-a', 'https://example.com', 1, 100, 1, 1, 1)",
        )
        .bind(provider_id)
        .execute(pool)
        .await
        .expect("insert endpoint");
        let key_id = sqlx::query(
            "INSERT INTO upstream_keys (provider_id, name, secret_enc, enabled, priority, weight, created_at_ms, updated_at_ms) VALUES (?, 'key-a', 'encrypted', 1, 100, 1, 1, 1) RETURNING id",
        )
        .bind(provider_id)
        .fetch_one(pool)
        .await
        .expect("insert key")
        .get::<i64, _>("id");
        sqlx::query(
            "INSERT INTO upstream_key_models (upstream_key_id, model_name, enabled, created_at_ms, updated_at_ms) VALUES (?, 'model-a', 1, 1, 1)",
        )
        .bind(key_id)
        .execute(pool)
        .await
        .expect("insert key model");
        sqlx::query(
            "INSERT INTO provider_models (provider_id, upstream_model, enabled, created_at_ms, updated_at_ms) VALUES (?, 'model-a', 1, 1, 1)",
        )
        .bind(provider_id)
        .execute(pool)
        .await
        .expect("insert provider model");
        let route_id = sqlx::query(
            "INSERT INTO model_routes (model_name, enabled, created_at_ms, updated_at_ms) VALUES ('route-a', 1, 1, 1) RETURNING id",
        )
        .fetch_one(pool)
        .await
        .expect("insert route")
        .get::<i64, _>("id");
        sqlx::query("INSERT INTO model_route_providers (route_id, provider_id) VALUES (?, ?)")
            .bind(route_id)
            .bind(provider_id)
            .execute(pool)
            .await
            .expect("insert route provider");
        let alias_id = sqlx::query(
            "INSERT INTO model_aliases (name, enabled, mode, created_at_ms, updated_at_ms) VALUES ('alias-a', 1, 'ordered', 1, 1) RETURNING id",
        )
        .fetch_one(pool)
        .await
        .expect("insert alias")
        .get::<i64, _>("id");
        sqlx::query(
            "INSERT INTO model_alias_targets (alias_id, provider_id, upstream_model, enabled, priority, weight, created_at_ms, updated_at_ms) VALUES (?, ?, 'model-a', 1, 100, 1, 1, 1)",
        )
        .bind(alias_id)
        .bind(provider_id)
        .execute(pool)
        .await
        .expect("insert alias target");

        db.delete_upstream_provider(provider_id)
            .await
            .expect("delete provider");

        let row = sqlx::query(
            r#"
SELECT
  (SELECT COUNT(*) FROM upstream_providers) AS providers,
  (SELECT COUNT(*) FROM upstream_endpoints) AS endpoints,
  (SELECT COUNT(*) FROM upstream_keys) AS keys,
  (SELECT COUNT(*) FROM upstream_key_models) AS key_models,
  (SELECT COUNT(*) FROM provider_models) AS provider_models,
  (SELECT COUNT(*) FROM model_route_providers) AS route_providers,
  (SELECT COUNT(*) FROM model_alias_targets) AS alias_targets,
  (SELECT COUNT(*) FROM model_routes) AS routes,
  (SELECT COUNT(*) FROM model_aliases) AS aliases
"#,
        )
        .fetch_one(pool)
        .await
        .expect("read cascade counts");
        let counts = [
            row.get::<i64, _>("providers"),
            row.get::<i64, _>("endpoints"),
            row.get::<i64, _>("keys"),
            row.get::<i64, _>("key_models"),
            row.get::<i64, _>("provider_models"),
            row.get::<i64, _>("route_providers"),
            row.get::<i64, _>("alias_targets"),
            row.get::<i64, _>("routes"),
            row.get::<i64, _>("aliases"),
        ];

        assert_eq!(counts, [0, 0, 0, 0, 0, 0, 0, 1, 1]);
    }

    async fn explain_sqlite_plan(pool: &SqlitePool, sql: &str) -> String {
        let query = format!("EXPLAIN QUERY PLAN {sql}");
        let rows = sqlx::query(&query)
            .persistent(false)
            .fetch_all(pool)
            .await
            .expect("explain query plan");
        rows.into_iter()
            .map(|row| row.get::<String, _>("detail"))
            .collect::<Vec<_>>()
            .join(" | ")
    }

    #[tokio::test]
    async fn explain_query_plan_hits_partial_and_composite_indexes_without_redundant_duplicates() {
        let db = sqlite_memory_db().await;
        let Database::Sqlite(pool) = &db else {
            panic!("expected sqlite db");
        };

        // 1. Verify redundant/misordered duplicate indexes are dropped
        let index_names: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'index' AND name IS NOT NULL",
        )
        .fetch_all(pool)
        .await
        .expect("list indexes");
        for dropped in [
            "idx_api_keys_key_hash",
            "idx_provider_models_provider",
            "idx_upstream_key_models_key",
            "idx_model_prices_active_scope",
            "idx_codex_oauth_accounts_provider",
        ] {
            assert!(
                !index_names.iter().any(|name| name == dropped),
                "redundant index {dropped} should not exist"
            );
        }

        // 2. Reconciliation query (when all price cards are complete) hits both partial unpriced indexes
        let recon_plan = explain_sqlite_plan(
            pool,
            r#"
SELECT
  provider_id, model, price_version_id, price_tier_index,
  CASE WHEN input_tokens > 0 THEN 1 ELSE 0 END,
  CASE WHEN output_tokens > 0 THEN 1 ELSE 0 END,
  CASE WHEN cache_read_input_tokens > 0 THEN 1 ELSE 0 END,
  CASE WHEN cache_creation_input_tokens > 0 THEN 1 ELSE 0 END
FROM (
  SELECT provider_id, model, price_version_id, price_tier_index,
         input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens
  FROM stats_events
  WHERE time_ms >= 0 AND time_ms <= 9999999999999
    AND usage_observed != 0 AND model IS NOT NULL AND TRIM(model) != ''
    AND (price_version_id IS NULL OR price_version_id <= 0 OR price_tier_index IS NULL OR price_tier_index < 0)
  UNION ALL
  SELECT provider_id, model, price_version_id, price_tier_index,
         input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens
  FROM request_logs
  WHERE time_ms >= 0 AND time_ms <= 9999999999999
    AND usage_observed != 0 AND model IS NOT NULL AND TRIM(model) != ''
    AND span_kind IN ('request', 'ws_turn')
    AND (price_version_id IS NULL OR price_version_id <= 0 OR price_tier_index IS NULL OR price_tier_index < 0)
)
GROUP BY 1, 2, 3, 4, 5, 6, 7, 8
ORDER BY 1, 2, 3, 4
"#,
        )
        .await;
        assert!(
            recon_plan.contains("idx_stats_events_unpriced_time"),
            "expected idx_stats_events_unpriced_time in plan: {recon_plan}"
        );
        assert!(
            recon_plan.contains("idx_request_logs_unpriced_time"),
            "expected idx_request_logs_unpriced_time in plan: {recon_plan}"
        );

        // 3. Incomplete price version branch hits price_version_time indexes
        let incomplete_plan = explain_sqlite_plan(
            pool,
            r#"
SELECT provider_id, model FROM stats_events
WHERE time_ms >= 0 AND time_ms <= 9999999999999
  AND price_version_id IS NOT NULL AND price_version_id IN (7, 9)
UNION ALL
SELECT provider_id, model FROM request_logs
WHERE time_ms >= 0 AND time_ms <= 9999999999999
  AND price_version_id IS NOT NULL AND price_version_id IN (7, 9)
"#,
        )
        .await;
        assert!(
            incomplete_plan.contains("idx_stats_events_price_version_time"),
            "expected idx_stats_events_price_version_time in plan: {incomplete_plan}"
        );
        assert!(
            incomplete_plan.contains("idx_request_logs_price_version_time"),
            "expected idx_request_logs_price_version_time in plan: {incomplete_plan}"
        );

        // 4. list_latest_model_prices walks idx_model_prices_one_active_scope with no TEMP B-TREE FOR ORDER BY
        let latest_prices_plan = explain_sqlite_plan(
            pool,
            r#"
SELECT id, provider_id, model_name, price_data_json, created_at_ms, updated_at_ms
FROM model_prices
WHERE active != 0
ORDER BY COALESCE(provider_id, -1) ASC, model_name ASC
"#,
        )
        .await;
        assert!(
            latest_prices_plan.contains("idx_model_prices_one_active_scope"),
            "expected idx_model_prices_one_active_scope in plan: {latest_prices_plan}"
        );
        assert!(
            !latest_prices_plan.contains("TEMP B-TREE"),
            "unexpected TEMP B-TREE in list_latest_model_prices plan: {latest_prices_plan}"
        );

        // 5. Missing-price lookup uses idx_model_prices_active_model_provider
        let missing_prices_plan = explain_sqlite_plan(
            pool,
            r#"
SELECT 1 FROM provider_models pm
WHERE pm.enabled != 0 AND NOT EXISTS (
  SELECT 1 FROM model_prices mp
  WHERE mp.active != 0
    AND mp.model_name = pm.upstream_model
    AND (mp.provider_id IS NULL OR mp.provider_id = pm.provider_id)
) LIMIT 1
"#,
        )
        .await;
        assert!(
            missing_prices_plan.contains("idx_model_prices_active_model_provider"),
            "expected idx_model_prices_active_model_provider in plan: {missing_prices_plan}"
        );

        // 6. Request logs filtered by provider_id or anomaly_only hit dedicated indexes
        let provider_logs_plan = explain_sqlite_plan(
            pool,
            "SELECT id FROM request_logs WHERE provider_id = 1 AND time_ms >= 100 ORDER BY time_ms DESC LIMIT 50",
        )
        .await;
        assert!(
            provider_logs_plan.contains("idx_request_logs_provider_time"),
            "expected idx_request_logs_provider_time in plan: {provider_logs_plan}"
        );

        let anomaly_logs_plan = explain_sqlite_plan(
            pool,
            "SELECT id FROM request_logs WHERE (http_status >= 400 OR (error_type IS NOT NULL AND TRIM(error_type) <> '')) ORDER BY time_ms DESC LIMIT 50",
        )
        .await;
        assert!(
            anomaly_logs_plan.contains("idx_request_logs_anomaly_time"),
            "expected idx_request_logs_anomaly_time in plan: {anomaly_logs_plan}"
        );

        // 7. Global API key spend window query hits idx_api_key_spend_events_time
        let spend_plan = explain_sqlite_plan(
            pool,
            "SELECT api_key_id, time_ms, cost_usd FROM api_key_spend_events WHERE time_ms >= 1000 ORDER BY time_ms DESC",
        )
        .await;
        assert!(
            spend_plan.contains("idx_api_key_spend_events_time"),
            "expected idx_api_key_spend_events_time in plan: {spend_plan}"
        );
    }

    #[tokio::test]
    async fn overview_cube_fold_matches_legacy_five_query_aggregations() {
        let db = sqlite_memory_db().await;
        let p1 = db
            .insert_upstream_provider(
                "openai-main",
                "openai",
                true,
                100,
                1,
                true,
                false,
                &[],
                &RequestOverrides::default(),
                "round_robin",
                2,
                None,
                true,
                3,
                30_000,
                2,
                10,
            )
            .await
            .expect("insert provider 1");
        let p2 = db
            .insert_upstream_provider(
                "anthropic-sub",
                "anthropic_messages",
                true,
                90,
                1,
                true,
                false,
                &[],
                &RequestOverrides::default(),
                "round_robin",
                2,
                None,
                true,
                3,
                30_000,
                2,
                10,
            )
            .await
            .expect("insert provider 2");
        let k1 = db
            .insert_api_key(
                "hash-k1",
                &ApiKeySettings {
                    name: "agent-alpha",
                    enabled: true,
                    expires_at_ms: None,
                    log_enabled: true,
                    usage_limit: None,
                },
                10,
            )
            .await
            .expect("insert key 1");
        let k2 = db
            .insert_api_key(
                "hash-k2",
                &ApiKeySettings {
                    name: "agent-beta",
                    enabled: true,
                    expires_at_ms: None,
                    log_enabled: true,
                    usage_limit: None,
                },
                10,
            )
            .await
            .expect("insert key 2");

        let complete_price = db
            .insert_model_price(
                None,
                "gpt-5.4",
                r#"{"schema_version":2,"unit":"usd_per_million_tokens","base":{"input":"2.5","output":"10","cache_read":"0.25","cache_write":"2.5"},"tiers":[]}"#,
                10,
            )
            .await
            .expect("insert complete price");
        let Database::Sqlite(pool) = &db else {
            panic!("expected sqlite db");
        };
        let incomplete_price: i64 = sqlx::query_scalar(
            r#"INSERT INTO model_prices (provider_id, model_name, price_data_json, active, created_at_ms, updated_at_ms)
               VALUES (?, 'claude-sonnet-4-6', '{"input_cost_per_token":"0.000003","output_cost_per_token":"0.000015"}', 1, 10, 10)
               RETURNING id"#,
        )
        .bind(p2)
        .fetch_one(pool)
        .await
        .expect("insert legacy incomplete price");

        let hour = 3_600_000_i64;
        let base = 1_735_689_600_000_i64; // 2025-01-01T00:00:00Z (08:00 Beijing)
        let events = vec![
            StatsEventRow {
                id: "01J00000000000000000000001".to_string(),
                time_ms: base + 100,
                api_key_id: k1,
                provider_id: Some(p1),
                endpoint_id: Some(1),
                upstream_key_id: Some(1),
                api_format: "openai_responses".to_string(),
                model: Some("gpt-5.4".to_string()),
                http_status: Some(200),
                error_type: None,
                input_tokens: 1_200,
                output_tokens: 300,
                cache_read_input_tokens: 8_000,
                cache_creation_input_tokens: 0,
                reasoning_output_tokens: 100,
                usage_observed: true,
                price_version_id: Some(complete_price),
                price_tier_index: Some(0),
                duration_ms: Some(420),
                created_at_ms: base + 100,
            },
            StatsEventRow {
                id: "01J00000000000000000000002".to_string(),
                time_ms: base + 900,
                api_key_id: k1,
                provider_id: Some(p1),
                endpoint_id: Some(1),
                upstream_key_id: Some(1),
                api_format: "openai_responses".to_string(),
                model: Some("gpt-5.4".to_string()),
                http_status: Some(200),
                error_type: Some("client_disconnected".to_string()),
                input_tokens: 0,
                output_tokens: 0,
                cache_read_input_tokens: 0,
                cache_creation_input_tokens: 0,
                reasoning_output_tokens: 0,
                usage_observed: false,
                price_version_id: Some(0),
                price_tier_index: Some(-1),
                duration_ms: Some(1_500),
                created_at_ms: base + 900,
            },
            StatsEventRow {
                id: "01J00000000000000000000003".to_string(),
                time_ms: base + hour + 250,
                api_key_id: k2,
                provider_id: Some(p2),
                endpoint_id: Some(2),
                upstream_key_id: Some(2),
                api_format: "anthropic_messages".to_string(),
                model: Some("claude-sonnet-4-6".to_string()),
                http_status: Some(200),
                error_type: None,
                input_tokens: 2_000,
                output_tokens: 500,
                cache_read_input_tokens: 0,
                cache_creation_input_tokens: 0,
                reasoning_output_tokens: 0,
                usage_observed: true,
                price_version_id: Some(incomplete_price),
                price_tier_index: Some(0),
                duration_ms: Some(2_400),
                created_at_ms: base + hour + 250,
            },
            StatsEventRow {
                id: "01J00000000000000000000004".to_string(),
                time_ms: base + hour + 750,
                api_key_id: k2,
                provider_id: Some(p2),
                endpoint_id: Some(2),
                upstream_key_id: Some(2),
                api_format: "anthropic_messages".to_string(),
                model: Some("claude-sonnet-4-6".to_string()),
                http_status: Some(200),
                error_type: None,
                input_tokens: 1_500,
                output_tokens: 400,
                cache_read_input_tokens: 900,
                cache_creation_input_tokens: 0,
                reasoning_output_tokens: 0,
                usage_observed: true,
                price_version_id: Some(incomplete_price),
                price_tier_index: Some(0),
                duration_ms: Some(6_200),
                created_at_ms: base + hour + 750,
            },
            StatsEventRow {
                id: "01J00000000000000000000005".to_string(),
                time_ms: base + 2 * hour + 50,
                api_key_id: k2,
                provider_id: None,
                endpoint_id: None,
                upstream_key_id: None,
                api_format: "openai_chat".to_string(),
                model: Some("unpriced-local".to_string()),
                http_status: Some(502),
                error_type: Some("upstream_http_error".to_string()),
                input_tokens: 100,
                output_tokens: 0,
                cache_read_input_tokens: 0,
                cache_creation_input_tokens: 0,
                reasoning_output_tokens: 0,
                usage_observed: true,
                price_version_id: None,
                price_tier_index: None,
                duration_ms: Some(18_000),
                created_at_ms: base + 2 * hour + 50,
            },
        ];
        db.insert_stats_events(&events)
            .await
            .expect("insert events");

        let from_ms = base;
        let to_ms = base + 3 * hour;
        let cube = db
            .aggregate_stats_overview_cube(from_ms, to_ms, hour)
            .await
            .expect("overview cube");
        let folded = crate::cache::query_cache::fold_stats_overview_cube(&cube);

        let expected_buckets = db
            .aggregate_stats_series(from_ms, to_ms, hour)
            .await
            .expect("legacy series");
        let expected_series_cost = db
            .aggregate_stats_series_cost_groups(from_ms, to_ms, hour)
            .await
            .expect("legacy series cost");
        let expected_pricing_groups = db
            .aggregate_pricing_usage_groups(from_ms, to_ms)
            .await
            .expect("legacy pricing groups");
        let expected_usage_breakdown = db
            .aggregate_stats_usage_breakdown(from_ms, to_ms, true)
            .await
            .expect("legacy usage breakdown");
        let mut expected_api_keys = db
            .aggregate_stats_api_key_breakdown(from_ms, to_ms)
            .await
            .expect("legacy api key breakdown");
        expected_api_keys.sort_by(|a, b| {
            (
                a.api_key_id,
                a.provider_id,
                a.usage_observed,
                a.price_version_id,
                a.price_tier_index,
            )
                .cmp(&(
                    b.api_key_id,
                    b.provider_id,
                    b.usage_observed,
                    b.price_version_id,
                    b.price_tier_index,
                ))
        });

        assert_eq!(folded.buckets, expected_buckets);
        assert_eq!(folded.series_cost_groups, expected_series_cost);
        assert_eq!(folded.pricing_groups, expected_pricing_groups);
        assert_eq!(folded.usage_breakdown_all, expected_usage_breakdown);
        assert_eq!(folded.api_key_breakdown_rows, expected_api_keys);
    }

    #[tokio::test]
    async fn query_cache_hits_ram_and_invalidates_on_generation_bump() {
        let db = sqlite_memory_db().await;
        let cache = crate::cache::query_cache::QueryCache::new();
        let complete_id = db
            .insert_model_price(
                None,
                "gpt-5.4-mini",
                r#"{"schema_version":2,"unit":"usd_per_million_tokens","base":{"input":"0.4","output":"1.6","cache_read":"0.04","cache_write":"0.4"},"tiers":[]}"#,
                100,
            )
            .await
            .expect("insert complete price");
        assert!(
            cache
                .get_or_load_incomplete_price_version_ids(&db)
                .await
                .expect("incomplete ids")
                .is_empty()
        );

        let Database::Sqlite(pool) = &db else {
            panic!("expected sqlite db");
        };
        let incomplete_id: i64 = sqlx::query_scalar(
            r#"INSERT INTO model_prices (provider_id, model_name, price_data_json, active, created_at_ms, updated_at_ms)
               VALUES (NULL, 'partial-model', '{"input_cost_per_token":"0.000001","output_cost_per_token":"0.000002"}', 1, 101, 101)
               RETURNING id"#,
        )
        .fetch_one(pool)
        .await
        .expect("insert legacy incomplete price");
        assert_eq!(
            &*cache
                .get_or_load_incomplete_price_version_ids(&db)
                .await
                .expect("incomplete ids after insert"),
            &[incomplete_id]
        );

        let versions_first = cache
            .get_or_load_price_versions(&db, &[incomplete_id, complete_id, complete_id])
            .await
            .expect("load price versions");
        assert_eq!(versions_first.len(), 2);
        assert_eq!(versions_first[0].id, complete_id);
        assert_eq!(versions_first[1].id, incomplete_id);

        let cube_before = cache
            .get_or_load_overview_cube(&db, 0, 10_000, 3_600_000, false)
            .await
            .expect("cube before");
        assert!(cube_before.is_empty());

        let key_id = db
            .insert_api_key(
                "hash-cache-key",
                &ApiKeySettings {
                    name: "cache-key",
                    enabled: true,
                    expires_at_ms: None,
                    log_enabled: true,
                    usage_limit: None,
                },
                102,
            )
            .await
            .expect("insert api key");
        db.insert_stats_events(&[StatsEventRow {
            id: "01J00000000000000000009999".to_string(),
            time_ms: 5_000,
            api_key_id: key_id,
            provider_id: None,
            endpoint_id: None,
            upstream_key_id: None,
            api_format: "openai_responses".to_string(),
            model: Some("gpt-5.4-mini".to_string()),
            http_status: Some(200),
            error_type: None,
            input_tokens: 500,
            output_tokens: 120,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            reasoning_output_tokens: 0,
            usage_observed: true,
            price_version_id: Some(complete_id),
            price_tier_index: Some(0),
            duration_ms: Some(210),
            created_at_ms: 5_000,
        }])
        .await
        .expect("insert event");

        let cube_after = cache
            .get_or_load_overview_cube(&db, 0, 10_000, 3_600_000, false)
            .await
            .expect("cube after");
        assert_eq!(cube_after.len(), 1);
        assert_eq!(cube_after[0].request_count, 1);
        assert_eq!(cube_after[0].api_key_name.as_deref(), Some("cache-key"));
    }

    #[tokio::test]
    async fn apply_selected_provider_models_retains_metadata_and_respects_key_allowlists() {
        let db = sqlite_memory_db().await;
        let provider_id = db
            .insert_upstream_provider(
                "selective-provider",
                "openai_compatible",
                true,
                100,
                1,
                true,
                false,
                &[],
                &RequestOverrides::default(),
                "round_robin",
                2,
                None,
                true,
                3,
                30_000,
                2,
                100,
            )
            .await
            .expect("insert provider");

        db.add_provider_models(
            provider_id,
            &[
                "gpt-5.4".to_string(),
                "gpt-5.4-mini".to_string(),
                "locked-by-key".to_string(),
                "manual-keep".to_string(),
            ],
            100,
        )
        .await
        .expect("seed initial models");

        let seeded = db
            .list_provider_models_by_provider(provider_id)
            .await
            .expect("list seeded models");
        let gpt54_id = seeded
            .iter()
            .find(|m| m.upstream_model == "gpt-5.4")
            .expect("gpt-5.4 row")
            .id;
        db.update_provider_model(
            gpt54_id,
            ProviderModelPatch {
                alias: Some(Some("primary-gpt".to_string())),
                enabled: Some(false),
                responses_via_chat_enabled: Some(true),
                messages_via_chat_enabled: Some(true),
                messages_via_responses_enabled: Some(true),
            },
            150,
        )
        .await
        .expect("customize gpt-5.4 metadata");

        let Database::Sqlite(pool) = &db else {
            panic!("expected sqlite db");
        };
        let key_id: i64 = sqlx::query_scalar(
            "INSERT INTO upstream_keys (provider_id, name, secret_enc, enabled, priority, weight, created_at_ms, updated_at_ms) VALUES (?, 'key-a', 'enc', 1, 100, 1, 100, 100) RETURNING id",
        )
        .bind(provider_id)
        .fetch_one(pool)
        .await
        .expect("insert key");
        sqlx::query(
            "INSERT INTO upstream_key_models (upstream_key_id, model_name, enabled, created_at_ms, updated_at_ms) VALUES (?, 'locked-by-key', 1, 100, 100)",
        )
        .bind(key_id)
        .execute(pool)
        .await
        .expect("insert key allowlist model");

        db.apply_selected_provider_models(
            provider_id,
            &[
                "gpt-5.4".to_string(),
                "manual-keep".to_string(),
                "o4-mini".to_string(),
            ],
            Some(&[
                "gpt-5.4".to_string(),
                "gpt-5.4-mini".to_string(),
                "o4-mini".to_string(),
            ]),
            200,
        )
        .await
        .expect("apply selected models");

        let updated = db
            .list_provider_models_by_provider(provider_id)
            .await
            .expect("list updated models");
        let names = updated
            .iter()
            .map(|m| m.upstream_model.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            vec!["gpt-5.4", "locked-by-key", "manual-keep", "o4-mini"]
        );

        let retained = updated
            .iter()
            .find(|m| m.upstream_model == "gpt-5.4")
            .expect("retained gpt-5.4");
        assert_eq!(retained.alias.as_deref(), Some("primary-gpt"));
        assert!(!retained.enabled);
        assert!(retained.available);
        assert!(retained.responses_via_chat_enabled);
        assert!(retained.messages_via_chat_enabled);

        let manual = updated
            .iter()
            .find(|m| m.upstream_model == "manual-keep")
            .expect("manual-keep");
        assert!(!manual.available);

        let locked = updated
            .iter()
            .find(|m| m.upstream_model == "locked-by-key")
            .expect("locked-by-key");
        assert!(locked.available);

        let added = updated
            .iter()
            .find(|m| m.upstream_model == "o4-mini")
            .expect("newly added o4-mini");
        assert!(added.enabled);
        assert!(added.available);
    }
}

async fn list_model_routes_sqlite(pool: &SqlitePool) -> Result<Vec<ModelRoute>, DbError> {
    let routes_rows = sqlx::query(
        r#"
SELECT id, model_name, enabled
FROM model_routes
ORDER BY model_name ASC
"#,
    )
    .fetch_all(pool)
    .await?;

    let mapping_rows = sqlx::query(
        r#"
SELECT route_id, provider_id
FROM model_route_providers
"#,
    )
    .fetch_all(pool)
    .await?;

    let mut provider_ids_by_route: HashMap<i64, Vec<i64>> = HashMap::new();
    for row in mapping_rows {
        provider_ids_by_route
            .entry(row.get::<i64, _>("route_id"))
            .or_default()
            .push(row.get::<i64, _>("provider_id"));
    }

    Ok(routes_rows
        .into_iter()
        .map(|row| {
            let id = row.get::<i64, _>("id");
            ModelRoute {
                id,
                model_name: row.get::<String, _>("model_name"),
                enabled: row.get::<i64, _>("enabled") != 0,
                provider_ids: provider_ids_by_route.remove(&id).unwrap_or_default(),
            }
        })
        .collect())
}

async fn list_model_routes_postgres(pool: &PgPool) -> Result<Vec<ModelRoute>, DbError> {
    let routes_rows = sqlx::query(
        r#"
SELECT id, model_name, enabled
FROM model_routes
ORDER BY model_name ASC
"#,
    )
    .fetch_all(pool)
    .await?;

    let mapping_rows = sqlx::query(
        r#"
SELECT route_id, provider_id
FROM model_route_providers
"#,
    )
    .fetch_all(pool)
    .await?;

    let mut provider_ids_by_route: HashMap<i64, Vec<i64>> = HashMap::new();
    for row in mapping_rows {
        provider_ids_by_route
            .entry(row.get::<i64, _>("route_id"))
            .or_default()
            .push(row.get::<i64, _>("provider_id"));
    }

    Ok(routes_rows
        .into_iter()
        .map(|row| {
            let id = row.get::<i64, _>("id");
            ModelRoute {
                id,
                model_name: row.get::<String, _>("model_name"),
                enabled: row.get::<bool, _>("enabled"),
                provider_ids: provider_ids_by_route.remove(&id).unwrap_or_default(),
            }
        })
        .collect())
}

fn normalize_model_price_data(json: &str) -> Result<String, DbError> {
    let value: Value = serde_json::from_str(json)
        .map_err(|error| DbError::new(format!("invalid price_data_json: {error}")))?;
    let price = PriceCard::from_json(&value).map_err(DbError::new)?;
    serde_json::to_string(&price.to_json())
        .map_err(|error| DbError::new(format!("invalid normalized price data: {error}")))
}

async fn insert_model_price_sqlite(
    pool: &SqlitePool,
    provider_id: Option<i64>,
    model_name: &str,
    normalized_json: &str,
    now_ms: i64,
) -> Result<i64, DbError> {
    let mut tx = pool.begin().await?;
    let mut deactivate =
        QueryBuilder::<Sqlite>::new("UPDATE model_prices SET active = 0, updated_at_ms = ");
    deactivate
        .push_bind(now_ms)
        .push(" WHERE active != 0 AND model_name = ")
        .push_bind(model_name);
    match provider_id {
        Some(provider_id) => {
            deactivate
                .push(" AND provider_id = ")
                .push_bind(provider_id);
        }
        None => {
            deactivate.push(" AND provider_id IS NULL");
        }
    }
    deactivate.build().execute(&mut *tx).await?;

    let result = sqlx::query(
        r#"
INSERT INTO model_prices (
  provider_id, model_name, price_data_json, active, created_at_ms, updated_at_ms
) VALUES (?, ?, ?, 1, ?, ?)
"#,
    )
    .bind(provider_id)
    .bind(model_name)
    .bind(normalized_json)
    .bind(now_ms)
    .bind(now_ms)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(result.last_insert_rowid())
}

async fn insert_model_price_postgres(
    pool: &PgPool,
    provider_id: Option<i64>,
    model_name: &str,
    normalized_json: &str,
    now_ms: i64,
) -> Result<i64, DbError> {
    let mut tx = pool.begin().await?;
    let mut deactivate =
        QueryBuilder::<Postgres>::new("UPDATE model_prices SET active = FALSE, updated_at_ms = ");
    deactivate
        .push_bind(now_ms)
        .push(" WHERE active AND model_name = ")
        .push_bind(model_name);
    match provider_id {
        Some(provider_id) => {
            deactivate
                .push(" AND provider_id = ")
                .push_bind(provider_id);
        }
        None => {
            deactivate.push(" AND provider_id IS NULL");
        }
    }
    deactivate.build().execute(&mut *tx).await?;

    let row = sqlx::query(
        r#"
INSERT INTO model_prices (
  provider_id, model_name, price_data_json, active, created_at_ms, updated_at_ms
) VALUES ($1, $2, $3, TRUE, $4, $5)
RETURNING id
"#,
    )
    .bind(provider_id)
    .bind(model_name)
    .bind(normalized_json)
    .bind(now_ms)
    .bind(now_ms)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row.get::<i64, _>("id"))
}

async fn update_model_price_sqlite(
    pool: &SqlitePool,
    price_id: i64,
    normalized_json: &str,
    now_ms: i64,
) -> Result<Option<i64>, DbError> {
    let mut tx = pool.begin().await?;
    let current = sqlx::query(
        "SELECT provider_id, model_name FROM model_prices WHERE id = ? AND active != 0",
    )
    .bind(price_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(current) = current else {
        tx.rollback().await?;
        return Ok(None);
    };
    let provider_id = current.get::<Option<i64>, _>("provider_id");
    let model_name = current.get::<String, _>("model_name");
    sqlx::query("UPDATE model_prices SET active = 0, updated_at_ms = ? WHERE id = ?")
        .bind(now_ms)
        .bind(price_id)
        .execute(&mut *tx)
        .await?;
    let result = sqlx::query(
        r#"
INSERT INTO model_prices (
  provider_id, model_name, price_data_json, active, created_at_ms, updated_at_ms
) VALUES (?, ?, ?, 1, ?, ?)
"#,
    )
    .bind(provider_id)
    .bind(model_name)
    .bind(normalized_json)
    .bind(now_ms)
    .bind(now_ms)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(result.last_insert_rowid()))
}

async fn update_model_price_postgres(
    pool: &PgPool,
    price_id: i64,
    normalized_json: &str,
    now_ms: i64,
) -> Result<Option<i64>, DbError> {
    let mut tx = pool.begin().await?;
    let current = sqlx::query(
        "SELECT provider_id, model_name FROM model_prices WHERE id = $1 AND active FOR UPDATE",
    )
    .bind(price_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(current) = current else {
        tx.rollback().await?;
        return Ok(None);
    };
    let provider_id = current.get::<Option<i64>, _>("provider_id");
    let model_name = current.get::<String, _>("model_name");
    sqlx::query("UPDATE model_prices SET active = FALSE, updated_at_ms = $1 WHERE id = $2")
        .bind(now_ms)
        .bind(price_id)
        .execute(&mut *tx)
        .await?;
    let row = sqlx::query(
        r#"
INSERT INTO model_prices (
  provider_id, model_name, price_data_json, active, created_at_ms, updated_at_ms
) VALUES ($1, $2, $3, TRUE, $4, $5)
RETURNING id
"#,
    )
    .bind(provider_id)
    .bind(model_name)
    .bind(normalized_json)
    .bind(now_ms)
    .bind(now_ms)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(row.get::<i64, _>("id")))
}

async fn deactivate_model_price_sqlite(
    pool: &SqlitePool,
    price_id: i64,
    now_ms: i64,
) -> Result<Option<ModelPrice>, DbError> {
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        r#"
SELECT id, provider_id, model_name, price_data_json, created_at_ms, updated_at_ms
FROM model_prices
WHERE id = ? AND active != 0
"#,
    )
    .bind(price_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        tx.rollback().await?;
        return Ok(None);
    };
    sqlx::query("UPDATE model_prices SET active = 0, updated_at_ms = ? WHERE id = ?")
        .bind(now_ms)
        .bind(price_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some(ModelPrice {
        id: row.get::<i64, _>("id"),
        provider_id: row.get::<Option<i64>, _>("provider_id"),
        model_name: row.get::<String, _>("model_name"),
        price: parse_model_price_data(&row.get::<String, _>("price_data_json"))?,
        created_at_ms: row.get::<i64, _>("created_at_ms"),
        updated_at_ms: now_ms,
    }))
}

async fn deactivate_model_price_postgres(
    pool: &PgPool,
    price_id: i64,
    now_ms: i64,
) -> Result<Option<ModelPrice>, DbError> {
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        r#"
SELECT id, provider_id, model_name, price_data_json, created_at_ms, updated_at_ms
FROM model_prices
WHERE id = $1 AND active
FOR UPDATE
"#,
    )
    .bind(price_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        tx.rollback().await?;
        return Ok(None);
    };
    sqlx::query("UPDATE model_prices SET active = FALSE, updated_at_ms = $1 WHERE id = $2")
        .bind(now_ms)
        .bind(price_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some(ModelPrice {
        id: row.get::<i64, _>("id"),
        provider_id: row.get::<Option<i64>, _>("provider_id"),
        model_name: row.get::<String, _>("model_name"),
        price: parse_model_price_data(&row.get::<String, _>("price_data_json"))?,
        created_at_ms: row.get::<i64, _>("created_at_ms"),
        updated_at_ms: now_ms,
    }))
}

async fn list_latest_model_prices_sqlite(pool: &SqlitePool) -> Result<Vec<ModelPrice>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT id, provider_id, model_name, price_data_json, created_at_ms, updated_at_ms
FROM model_prices
WHERE active != 0
ORDER BY COALESCE(provider_id, -1) ASC, model_name ASC
"#,
    )
    .fetch_all(pool)
    .await?;

    let mut out = Vec::new();
    let mut seen: HashMap<(Option<i64>, String), ()> = HashMap::new();

    for row in rows {
        let provider_id = row.get::<Option<i64>, _>("provider_id");
        let model_name = row.get::<String, _>("model_name");
        let dedupe_key = (provider_id, model_name.clone());
        if seen.contains_key(&dedupe_key) {
            continue;
        }
        seen.insert(dedupe_key, ());

        let price_data_json = row.get::<String, _>("price_data_json");
        let price = parse_model_price_data(&price_data_json)?;

        out.push(ModelPrice {
            id: row.get::<i64, _>("id"),
            provider_id,
            model_name,
            price,
            created_at_ms: row.get::<i64, _>("created_at_ms"),
            updated_at_ms: row.get::<i64, _>("updated_at_ms"),
        });
    }

    Ok(out)
}

async fn list_latest_model_prices_postgres(pool: &PgPool) -> Result<Vec<ModelPrice>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT id, provider_id, model_name, price_data_json, created_at_ms, updated_at_ms
FROM model_prices
WHERE active
ORDER BY (provider_id IS NOT NULL) ASC, provider_id ASC, model_name ASC, created_at_ms DESC, id DESC
"#,
    )
    .fetch_all(pool)
    .await?;

    let mut out = Vec::new();
    let mut seen: HashMap<(Option<i64>, String), ()> = HashMap::new();

    for row in rows {
        let provider_id = row.get::<Option<i64>, _>("provider_id");
        let model_name = row.get::<String, _>("model_name");
        let dedupe_key = (provider_id, model_name.clone());
        if seen.contains_key(&dedupe_key) {
            continue;
        }
        seen.insert(dedupe_key, ());

        let price_data_json = row.get::<String, _>("price_data_json");
        let price = parse_model_price_data(&price_data_json)?;

        out.push(ModelPrice {
            id: row.get::<i64, _>("id"),
            provider_id,
            model_name,
            price,
            created_at_ms: row.get::<i64, _>("created_at_ms"),
            updated_at_ms: row.get::<i64, _>("updated_at_ms"),
        });
    }

    Ok(out)
}

async fn list_price_versions_sqlite(
    pool: &SqlitePool,
    ids: &[i64],
) -> Result<Vec<PriceVersion>, DbError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut qb =
        QueryBuilder::<Sqlite>::new("SELECT id, price_data_json FROM model_prices WHERE id IN (");
    {
        let mut separated = qb.separated(", ");
        for id in ids {
            separated.push_bind(*id);
        }
        separated.push_unseparated(") ORDER BY id ASC");
    }
    let rows = qb.build().persistent(false).fetch_all(pool).await?;
    rows.into_iter()
        .map(|row| {
            let price_data_json = row.get::<String, _>("price_data_json");
            Ok(PriceVersion {
                id: row.get::<i64, _>("id"),
                card: parse_model_price_data(&price_data_json)?,
            })
        })
        .collect()
}

async fn list_price_versions_postgres(
    pool: &PgPool,
    ids: &[i64],
) -> Result<Vec<PriceVersion>, DbError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut qb =
        QueryBuilder::<Postgres>::new("SELECT id, price_data_json FROM model_prices WHERE id IN (");
    {
        let mut separated = qb.separated(", ");
        for id in ids {
            separated.push_bind(*id);
        }
        separated.push_unseparated(") ORDER BY id ASC");
    }
    let rows = qb.build().persistent(false).fetch_all(pool).await?;
    rows.into_iter()
        .map(|row| {
            let price_data_json = row.get::<String, _>("price_data_json");
            Ok(PriceVersion {
                id: row.get::<i64, _>("id"),
                card: parse_model_price_data(&price_data_json)?,
            })
        })
        .collect()
}

fn parse_model_price_data(json: &str) -> Result<PriceCard, DbError> {
    let v: Value = serde_json::from_str(json)
        .map_err(|e| DbError::new(format!("invalid price_data_json: {e}")))?;
    PriceCard::from_json(&v).map_err(DbError::new)
}

#[cfg(test)]
async fn aggregate_stats_series_sqlite(
    pool: &SqlitePool,
    time_from_ms: i64,
    time_to_ms: i64,
    interval_ms: i64,
) -> Result<Vec<(i64, StatsOverviewAggRow)>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT
  ((time_ms + 28800000) / ?3) * ?3 - 28800000 AS bucket_start_ms,
  COALESCE(SUM(CASE WHEN COALESCE(http_status, 500) < 400 AND error_type IS NULL THEN 1 ELSE 0 END), 0) AS request_success,
  COALESCE(SUM(CASE WHEN COALESCE(http_status, 500) >= 400 OR error_type IS NOT NULL THEN 1 ELSE 0 END), 0) AS request_failed,
  COALESCE(SUM(input_tokens), 0) AS input_tokens,
  COALESCE(SUM(output_tokens), 0) AS output_tokens,
  COALESCE(SUM(cache_read_input_tokens), 0) AS cache_read_input_tokens,
  COALESCE(SUM(cache_creation_input_tokens), 0) AS cache_creation_input_tokens,
  COALESCE(SUM(reasoning_output_tokens), 0) AS reasoning_output_tokens,
  COALESCE(SUM(CASE WHEN usage_observed != 0 THEN 1 ELSE 0 END), 0) AS usage_observed_requests,
  COALESCE(SUM(COALESCE(duration_ms, 0)), 0) AS wait_time_ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) < 500 THEN 1 ELSE 0 END), 0) AS latency_lt_500ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 500 AND COALESCE(duration_ms, 0) < 1000 THEN 1 ELSE 0 END), 0) AS latency_lt_1000ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 1000 AND COALESCE(duration_ms, 0) < 2000 THEN 1 ELSE 0 END), 0) AS latency_lt_2000ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 2000 AND COALESCE(duration_ms, 0) < 5000 THEN 1 ELSE 0 END), 0) AS latency_lt_5000ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 5000 AND COALESCE(duration_ms, 0) < 15000 THEN 1 ELSE 0 END), 0) AS latency_lt_15000ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 15000 THEN 1 ELSE 0 END), 0) AS latency_gte_15000ms
FROM stats_events
WHERE time_ms >= ?1 AND time_ms <= ?2
GROUP BY bucket_start_ms
ORDER BY bucket_start_ms
"#,
    )
    .bind(time_from_ms)
    .bind(time_to_ms)
    .bind(interval_ms)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            (
                row.get("bucket_start_ms"),
                row_to_stats_overview_agg_sqlite(row),
            )
        })
        .collect())
}

#[cfg(test)]
async fn aggregate_stats_series_postgres(
    pool: &PgPool,
    time_from_ms: i64,
    time_to_ms: i64,
    interval_ms: i64,
) -> Result<Vec<(i64, StatsOverviewAggRow)>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT
  ((time_ms + 28800000) / $3) * $3 - 28800000 AS bucket_start_ms,
  COALESCE(SUM(CASE WHEN COALESCE(http_status, 500) < 400 AND error_type IS NULL THEN 1 ELSE 0 END), 0)::BIGINT AS request_success,
  COALESCE(SUM(CASE WHEN COALESCE(http_status, 500) >= 400 OR error_type IS NOT NULL THEN 1 ELSE 0 END), 0)::BIGINT AS request_failed,
  COALESCE(SUM(input_tokens), 0)::BIGINT AS input_tokens,
  COALESCE(SUM(output_tokens), 0)::BIGINT AS output_tokens,
  COALESCE(SUM(cache_read_input_tokens), 0)::BIGINT AS cache_read_input_tokens,
  COALESCE(SUM(cache_creation_input_tokens), 0)::BIGINT AS cache_creation_input_tokens,
  COALESCE(SUM(reasoning_output_tokens), 0)::BIGINT AS reasoning_output_tokens,
  COALESCE(SUM(CASE WHEN usage_observed THEN 1 ELSE 0 END), 0)::BIGINT AS usage_observed_requests,
  COALESCE(SUM(COALESCE(duration_ms, 0)), 0)::BIGINT AS wait_time_ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) < 500 THEN 1 ELSE 0 END), 0)::BIGINT AS latency_lt_500ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 500 AND COALESCE(duration_ms, 0) < 1000 THEN 1 ELSE 0 END), 0)::BIGINT AS latency_lt_1000ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 1000 AND COALESCE(duration_ms, 0) < 2000 THEN 1 ELSE 0 END), 0)::BIGINT AS latency_lt_2000ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 2000 AND COALESCE(duration_ms, 0) < 5000 THEN 1 ELSE 0 END), 0)::BIGINT AS latency_lt_5000ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 5000 AND COALESCE(duration_ms, 0) < 15000 THEN 1 ELSE 0 END), 0)::BIGINT AS latency_lt_15000ms,
  COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 15000 THEN 1 ELSE 0 END), 0)::BIGINT AS latency_gte_15000ms
FROM stats_events
WHERE time_ms >= $1 AND time_ms <= $2
GROUP BY bucket_start_ms
ORDER BY bucket_start_ms
"#,
    )
    .bind(time_from_ms)
    .bind(time_to_ms)
    .bind(interval_ms)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            (
                row.get("bucket_start_ms"),
                row_to_stats_overview_agg_postgres(row),
            )
        })
        .collect())
}

#[cfg(test)]
async fn aggregate_stats_series_cost_groups_sqlite(
    pool: &SqlitePool,
    time_from_ms: i64,
    time_to_ms: i64,
    interval_ms: i64,
) -> Result<Vec<StatsSeriesCostGroupRow>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT
  ((time_ms + 28800000) / ?3) * ?3 - 28800000 AS bucket_start_ms,
  provider_id,
  NULLIF(price_version_id, 0) AS price_version_id,
  CASE WHEN price_tier_index < 0 THEN NULL ELSE price_tier_index END AS price_tier_index,
  COUNT(*) AS request_count,
  COALESCE(SUM(input_tokens), 0) AS input_tokens,
  COALESCE(SUM(output_tokens), 0) AS output_tokens,
  COALESCE(SUM(cache_read_input_tokens), 0) AS cache_read_input_tokens,
  COALESCE(SUM(cache_creation_input_tokens), 0) AS cache_creation_input_tokens
FROM stats_events
WHERE time_ms >= ?1 AND time_ms <= ?2 AND usage_observed != 0
GROUP BY 1, 2, 3, 4
ORDER BY 1, 2, 3, 4
"#,
    )
    .bind(time_from_ms)
    .bind(time_to_ms)
    .bind(interval_ms)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| StatsSeriesCostGroupRow {
            bucket_start_ms: row.get("bucket_start_ms"),
            provider_id: row.get("provider_id"),
            price_version_id: row.get("price_version_id"),
            price_tier_index: row.get("price_tier_index"),
            request_count: row.get("request_count"),
            input_tokens: row.get("input_tokens"),
            output_tokens: row.get("output_tokens"),
            cache_read_input_tokens: row.get("cache_read_input_tokens"),
            cache_creation_input_tokens: row.get("cache_creation_input_tokens"),
        })
        .collect())
}

#[cfg(test)]
async fn aggregate_stats_series_cost_groups_postgres(
    pool: &PgPool,
    time_from_ms: i64,
    time_to_ms: i64,
    interval_ms: i64,
) -> Result<Vec<StatsSeriesCostGroupRow>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT
  ((time_ms + 28800000) / $3) * $3 - 28800000 AS bucket_start_ms,
  provider_id,
  NULLIF(price_version_id, 0) AS price_version_id,
  CASE WHEN price_tier_index < 0 THEN NULL ELSE price_tier_index END AS price_tier_index,
  COUNT(*)::BIGINT AS request_count,
  COALESCE(SUM(input_tokens), 0)::BIGINT AS input_tokens,
  COALESCE(SUM(output_tokens), 0)::BIGINT AS output_tokens,
  COALESCE(SUM(cache_read_input_tokens), 0)::BIGINT AS cache_read_input_tokens,
  COALESCE(SUM(cache_creation_input_tokens), 0)::BIGINT AS cache_creation_input_tokens
FROM stats_events
WHERE time_ms >= $1 AND time_ms <= $2 AND usage_observed
GROUP BY 1, 2, 3, 4
ORDER BY 1, 2, 3, 4
"#,
    )
    .bind(time_from_ms)
    .bind(time_to_ms)
    .bind(interval_ms)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| StatsSeriesCostGroupRow {
            bucket_start_ms: row.get("bucket_start_ms"),
            provider_id: row.get("provider_id"),
            price_version_id: row.get("price_version_id"),
            price_tier_index: row.get("price_tier_index"),
            request_count: row.get("request_count"),
            input_tokens: row.get("input_tokens"),
            output_tokens: row.get("output_tokens"),
            cache_read_input_tokens: row.get("cache_read_input_tokens"),
            cache_creation_input_tokens: row.get("cache_creation_input_tokens"),
        })
        .collect())
}

async fn aggregate_stats_overview_cube_sqlite(
    pool: &SqlitePool,
    time_from_ms: i64,
    time_to_ms: i64,
    interval_ms: i64,
) -> Result<Vec<StatsOverviewCubeRow>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT
  agg.bucket_start_ms,
  agg.api_key_id,
  COALESCE(key.name, '') AS api_key_name,
  agg.provider_id,
  COALESCE(provider.name, '') AS provider_name,
  agg.model,
  agg.usage_observed,
  agg.raw_price_version_id,
  agg.raw_price_tier_index,
  agg.token_mask,
  agg.request_count,
  agg.request_success,
  agg.request_failed,
  agg.input_tokens,
  agg.output_tokens,
  agg.cache_read_input_tokens,
  agg.cache_creation_input_tokens,
  agg.reasoning_output_tokens,
  agg.usage_observed_requests,
  agg.wait_time_ms,
  agg.latency_lt_500ms,
  agg.latency_lt_1000ms,
  agg.latency_lt_2000ms,
  agg.latency_lt_5000ms,
  agg.latency_lt_15000ms,
  agg.latency_gte_15000ms
FROM (
  SELECT
    ((time_ms + 28800000) / ?3) * ?3 - 28800000 AS bucket_start_ms,
    api_key_id,
    provider_id,
    model,
    usage_observed,
    price_version_id AS raw_price_version_id,
    price_tier_index AS raw_price_tier_index,
    ((CASE WHEN input_tokens > 0 THEN 1 ELSE 0 END)
     | (CASE WHEN output_tokens > 0 THEN 2 ELSE 0 END)
     | (CASE WHEN cache_read_input_tokens > 0 THEN 4 ELSE 0 END)
     | (CASE WHEN cache_creation_input_tokens > 0 THEN 8 ELSE 0 END)) AS token_mask,
    COUNT(*) AS request_count,
    COALESCE(SUM(CASE WHEN COALESCE(http_status, 500) < 400 AND error_type IS NULL THEN 1 ELSE 0 END), 0) AS request_success,
    COALESCE(SUM(CASE WHEN COALESCE(http_status, 500) >= 400 OR error_type IS NOT NULL THEN 1 ELSE 0 END), 0) AS request_failed,
    COALESCE(SUM(input_tokens), 0) AS input_tokens,
    COALESCE(SUM(output_tokens), 0) AS output_tokens,
    COALESCE(SUM(cache_read_input_tokens), 0) AS cache_read_input_tokens,
    COALESCE(SUM(cache_creation_input_tokens), 0) AS cache_creation_input_tokens,
    COALESCE(SUM(reasoning_output_tokens), 0) AS reasoning_output_tokens,
    COALESCE(SUM(CASE WHEN usage_observed != 0 THEN 1 ELSE 0 END), 0) AS usage_observed_requests,
    COALESCE(SUM(COALESCE(duration_ms, 0)), 0) AS wait_time_ms,
    COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) < 500 THEN 1 ELSE 0 END), 0) AS latency_lt_500ms,
    COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 500 AND COALESCE(duration_ms, 0) < 1000 THEN 1 ELSE 0 END), 0) AS latency_lt_1000ms,
    COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 1000 AND COALESCE(duration_ms, 0) < 2000 THEN 1 ELSE 0 END), 0) AS latency_lt_2000ms,
    COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 2000 AND COALESCE(duration_ms, 0) < 5000 THEN 1 ELSE 0 END), 0) AS latency_lt_5000ms,
    COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 5000 AND COALESCE(duration_ms, 0) < 15000 THEN 1 ELSE 0 END), 0) AS latency_lt_15000ms,
    COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 15000 THEN 1 ELSE 0 END), 0) AS latency_gte_15000ms
  FROM stats_events
  WHERE time_ms >= ?1 AND time_ms <= ?2
  GROUP BY 1, 2, 3, 4, 5, 6, 7, 8
) agg
LEFT JOIN api_keys key ON key.id = agg.api_key_id
LEFT JOIN upstream_providers provider ON provider.id = agg.provider_id
"#,
    )
    .bind(time_from_ms)
    .bind(time_to_ms)
    .bind(interval_ms)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|row| {
            let bucket_start_ms = row.get("bucket_start_ms");
            let api_key_id = row.get("api_key_id");
            let api_key_name = Some(row.get::<String, _>("api_key_name")).filter(|s| !s.is_empty());
            let provider_id = row.get("provider_id");
            let provider_name =
                Some(row.get::<String, _>("provider_name")).filter(|s| !s.is_empty());
            let model = row.get("model");
            let usage_observed = row.get::<i64, _>("usage_observed") != 0;
            let raw_price_version_id = row.get("raw_price_version_id");
            let raw_price_tier_index = row.get("raw_price_tier_index");
            let token_mask = row.get("token_mask");
            let request_count = row.get("request_count");
            let agg = row_to_stats_overview_agg_sqlite(row);
            StatsOverviewCubeRow {
                bucket_start_ms,
                api_key_id,
                api_key_name,
                provider_id,
                provider_name,
                model,
                usage_observed,
                raw_price_version_id,
                raw_price_tier_index,
                token_mask,
                request_count,
                agg,
            }
        })
        .collect())
}

async fn aggregate_stats_overview_cube_postgres(
    pool: &PgPool,
    time_from_ms: i64,
    time_to_ms: i64,
    interval_ms: i64,
) -> Result<Vec<StatsOverviewCubeRow>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT
  agg.bucket_start_ms,
  agg.api_key_id,
  COALESCE(key.name, '') AS api_key_name,
  agg.provider_id,
  COALESCE(provider.name, '') AS provider_name,
  agg.model,
  agg.usage_observed,
  agg.raw_price_version_id,
  agg.raw_price_tier_index,
  agg.token_mask,
  agg.request_count,
  agg.request_success,
  agg.request_failed,
  agg.input_tokens,
  agg.output_tokens,
  agg.cache_read_input_tokens,
  agg.cache_creation_input_tokens,
  agg.reasoning_output_tokens,
  agg.usage_observed_requests,
  agg.wait_time_ms,
  agg.latency_lt_500ms,
  agg.latency_lt_1000ms,
  agg.latency_lt_2000ms,
  agg.latency_lt_5000ms,
  agg.latency_lt_15000ms,
  agg.latency_gte_15000ms
FROM (
  SELECT
    ((time_ms + 28800000) / $3) * $3 - 28800000 AS bucket_start_ms,
    api_key_id,
    provider_id,
    model,
    usage_observed,
    price_version_id AS raw_price_version_id,
    price_tier_index AS raw_price_tier_index,
    ((CASE WHEN input_tokens > 0 THEN 1 ELSE 0 END)
     | (CASE WHEN output_tokens > 0 THEN 2 ELSE 0 END)
     | (CASE WHEN cache_read_input_tokens > 0 THEN 4 ELSE 0 END)
     | (CASE WHEN cache_creation_input_tokens > 0 THEN 8 ELSE 0 END))::INTEGER AS token_mask,
    COUNT(*)::BIGINT AS request_count,
    COALESCE(SUM(CASE WHEN COALESCE(http_status, 500) < 400 AND error_type IS NULL THEN 1 ELSE 0 END), 0)::BIGINT AS request_success,
    COALESCE(SUM(CASE WHEN COALESCE(http_status, 500) >= 400 OR error_type IS NOT NULL THEN 1 ELSE 0 END), 0)::BIGINT AS request_failed,
    COALESCE(SUM(input_tokens), 0)::BIGINT AS input_tokens,
    COALESCE(SUM(output_tokens), 0)::BIGINT AS output_tokens,
    COALESCE(SUM(cache_read_input_tokens), 0)::BIGINT AS cache_read_input_tokens,
    COALESCE(SUM(cache_creation_input_tokens), 0)::BIGINT AS cache_creation_input_tokens,
    COALESCE(SUM(reasoning_output_tokens), 0)::BIGINT AS reasoning_output_tokens,
    COALESCE(SUM(CASE WHEN usage_observed THEN 1 ELSE 0 END), 0)::BIGINT AS usage_observed_requests,
    COALESCE(SUM(COALESCE(duration_ms, 0)), 0)::BIGINT AS wait_time_ms,
    COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) < 500 THEN 1 ELSE 0 END), 0)::BIGINT AS latency_lt_500ms,
    COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 500 AND COALESCE(duration_ms, 0) < 1000 THEN 1 ELSE 0 END), 0)::BIGINT AS latency_lt_1000ms,
    COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 1000 AND COALESCE(duration_ms, 0) < 2000 THEN 1 ELSE 0 END), 0)::BIGINT AS latency_lt_2000ms,
    COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 2000 AND COALESCE(duration_ms, 0) < 5000 THEN 1 ELSE 0 END), 0)::BIGINT AS latency_lt_5000ms,
    COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 5000 AND COALESCE(duration_ms, 0) < 15000 THEN 1 ELSE 0 END), 0)::BIGINT AS latency_lt_15000ms,
    COALESCE(SUM(CASE WHEN COALESCE(duration_ms, 0) >= 15000 THEN 1 ELSE 0 END), 0)::BIGINT AS latency_gte_15000ms
  FROM stats_events
  WHERE time_ms >= $1 AND time_ms <= $2
  GROUP BY 1, 2, 3, 4, 5, 6, 7, 8
) agg
LEFT JOIN api_keys key ON key.id = agg.api_key_id
LEFT JOIN upstream_providers provider ON provider.id = agg.provider_id
"#,
    )
    .bind(time_from_ms)
    .bind(time_to_ms)
    .bind(interval_ms)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|row| {
            let bucket_start_ms = row.get("bucket_start_ms");
            let api_key_id = row.get("api_key_id");
            let api_key_name = Some(row.get::<String, _>("api_key_name")).filter(|s| !s.is_empty());
            let provider_id = row.get("provider_id");
            let provider_name =
                Some(row.get::<String, _>("provider_name")).filter(|s| !s.is_empty());
            let model = row.get("model");
            let usage_observed = row.get::<bool, _>("usage_observed");
            let raw_price_version_id = row.get("raw_price_version_id");
            let raw_price_tier_index = row.get("raw_price_tier_index");
            let token_mask = row.get("token_mask");
            let request_count = row.get("request_count");
            let agg = row_to_stats_overview_agg_postgres(row);
            StatsOverviewCubeRow {
                bucket_start_ms,
                api_key_id,
                api_key_name,
                provider_id,
                provider_name,
                model,
                usage_observed,
                raw_price_version_id,
                raw_price_tier_index,
                token_mask,
                request_count,
                agg,
            }
        })
        .collect())
}

#[cfg(test)]
async fn aggregate_stats_api_key_breakdown_sqlite(
    pool: &SqlitePool,
    time_from_ms: i64,
    time_to_ms: i64,
) -> Result<Vec<StatsApiKeyBreakdownRow>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT
  agg.api_key_id,
  COALESCE(key.name, '') AS api_key_name,
  agg.provider_id,
  agg.usage_observed,
  agg.price_version_id,
  agg.price_tier_index,
  agg.request_count,
  agg.failed_requests,
  agg.duration_ms_sum,
  agg.input_tokens,
  agg.output_tokens,
  agg.cache_read_input_tokens,
  agg.cache_creation_input_tokens
FROM (
  SELECT
    api_key_id,
    provider_id,
    usage_observed,
    NULLIF(price_version_id, 0) AS price_version_id,
    CASE WHEN price_tier_index < 0 THEN NULL ELSE price_tier_index END AS price_tier_index,
    COUNT(*) AS request_count,
    COUNT(CASE WHEN COALESCE(http_status, 500) >= 400 OR error_type IS NOT NULL THEN 1 END) AS failed_requests,
    COALESCE(SUM(COALESCE(duration_ms, 0)), 0) AS duration_ms_sum,
    COALESCE(SUM(input_tokens), 0) AS input_tokens,
    COALESCE(SUM(output_tokens), 0) AS output_tokens,
    COALESCE(SUM(cache_read_input_tokens), 0) AS cache_read_input_tokens,
    COALESCE(SUM(cache_creation_input_tokens), 0) AS cache_creation_input_tokens
  FROM stats_events
  WHERE time_ms >= ?1 AND time_ms <= ?2
  GROUP BY 1, 2, 3, 4, 5
) agg
LEFT JOIN api_keys key ON key.id = agg.api_key_id
"#,
    )
    .bind(time_from_ms)
    .bind(time_to_ms)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| StatsApiKeyBreakdownRow {
            api_key_id: row.get("api_key_id"),
            api_key_name: Some(row.get::<String, _>("api_key_name")).filter(|s| !s.is_empty()),
            provider_id: row.get("provider_id"),
            usage_observed: row.get::<i64, _>("usage_observed") != 0,
            price_version_id: row.get("price_version_id"),
            price_tier_index: row.get("price_tier_index"),
            request_count: row.get("request_count"),
            failed_requests: row.get("failed_requests"),
            duration_ms_sum: row.get("duration_ms_sum"),
            input_tokens: row.get("input_tokens"),
            output_tokens: row.get("output_tokens"),
            cache_read_input_tokens: row.get("cache_read_input_tokens"),
            cache_creation_input_tokens: row.get("cache_creation_input_tokens"),
        })
        .collect())
}

#[cfg(test)]
async fn aggregate_stats_api_key_breakdown_postgres(
    pool: &PgPool,
    time_from_ms: i64,
    time_to_ms: i64,
) -> Result<Vec<StatsApiKeyBreakdownRow>, DbError> {
    let rows = sqlx::query(
        r#"
SELECT
  agg.api_key_id,
  COALESCE(key.name, '') AS api_key_name,
  agg.provider_id,
  agg.usage_observed,
  agg.price_version_id,
  agg.price_tier_index,
  agg.request_count,
  agg.failed_requests,
  agg.duration_ms_sum,
  agg.input_tokens,
  agg.output_tokens,
  agg.cache_read_input_tokens,
  agg.cache_creation_input_tokens
FROM (
  SELECT
    api_key_id,
    provider_id,
    usage_observed,
    NULLIF(price_version_id, 0) AS price_version_id,
    CASE WHEN price_tier_index < 0 THEN NULL ELSE price_tier_index END AS price_tier_index,
    COUNT(*)::BIGINT AS request_count,
    COUNT(CASE WHEN COALESCE(http_status, 500) >= 400 OR error_type IS NOT NULL THEN 1 END)::BIGINT AS failed_requests,
    COALESCE(SUM(COALESCE(duration_ms, 0)), 0)::BIGINT AS duration_ms_sum,
    COALESCE(SUM(input_tokens), 0)::BIGINT AS input_tokens,
    COALESCE(SUM(output_tokens), 0)::BIGINT AS output_tokens,
    COALESCE(SUM(cache_read_input_tokens), 0)::BIGINT AS cache_read_input_tokens,
    COALESCE(SUM(cache_creation_input_tokens), 0)::BIGINT AS cache_creation_input_tokens
  FROM stats_events
  WHERE time_ms >= $1 AND time_ms <= $2
  GROUP BY 1, 2, 3, 4, 5
) agg
LEFT JOIN api_keys key ON key.id = agg.api_key_id
"#,
    )
    .bind(time_from_ms)
    .bind(time_to_ms)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| StatsApiKeyBreakdownRow {
            api_key_id: row.get("api_key_id"),
            api_key_name: Some(row.get::<String, _>("api_key_name")).filter(|s| !s.is_empty()),
            provider_id: row.get("provider_id"),
            usage_observed: row.get("usage_observed"),
            price_version_id: row.get("price_version_id"),
            price_tier_index: row.get("price_tier_index"),
            request_count: row.get("request_count"),
            failed_requests: row.get("failed_requests"),
            duration_ms_sum: row.get("duration_ms_sum"),
            input_tokens: row.get("input_tokens"),
            output_tokens: row.get("output_tokens"),
            cache_read_input_tokens: row.get("cache_read_input_tokens"),
            cache_creation_input_tokens: row.get("cache_creation_input_tokens"),
        })
        .collect())
}
