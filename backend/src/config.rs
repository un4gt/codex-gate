use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use crate::selector::EndpointSelectorStrategy;

#[derive(Clone, Debug)]
pub struct Config {
    pub listen_addr: SocketAddr,
    pub codex_oauth_callback_listen_addr: SocketAddr,
    pub db_dsn: String,
    pub db_max_connections: u32,
    pub admin_token: String,
    pub master_key: String,
    pub inject_include_usage: bool,
    pub endpoint_selector_strategy: EndpointSelectorStrategy,
    pub circuit_breaker_failure_threshold: u32,
    pub circuit_breaker_open_ms: i64,
    pub api_key_cache_ttl: Duration,
    pub api_key_cache_max_entries: usize,
    pub upstream_cache_ttl: Duration,
    pub upstream_cache_stale_grace: Duration,
    pub max_request_bytes: usize,
    pub usage_capture_bytes: usize,
    pub usage_capture_tail_bytes: usize,
    pub log_queue_capacity: usize,
    pub stats_flush_interval: Duration,
    pub upstream_connect_timeout: Duration,
    pub upstream_pool_idle_timeout: Duration,
    pub upstream_pool_max_idle_per_host: usize,
    pub upstream_request_timeout: Duration,
    pub responses_input_tokens_uris: Vec<hyper::Uri>,
    pub affinity_ttl: Duration,
    pub affinity_max_entries: usize,
    pub stream_preflight_timeout: Duration,
    pub stream_preflight_max_bytes: usize,
    pub rate_limit_fallback_cooldown: Duration,
    pub upstream_stream_max: Duration,
    pub codex_quota_block_cap_ms: i64,
    pub request_log_retention_days: u32,
    pub stats_daily_retention_days: u32,
    pub retention_cleanup_interval: Duration,
    pub retention_delete_batch: usize,
    pub request_log_archive_enabled: bool,
    pub request_log_archive_dir: String,
    pub request_log_archive_compress: bool,
    pub static_dir: String,
    pub outbound_proxy_url: Option<String>,
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let listen_addr = getenv_parse("LISTEN_ADDR")
            .transpose()?
            .unwrap_or(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8080));
        let codex_oauth_callback_listen_addr = getenv_parse("CODEX_OAUTH_CALLBACK_LISTEN_ADDR")
            .transpose()?
            .unwrap_or(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1455));
        if codex_oauth_callback_listen_addr.port() != 1455 {
            return Err(
                "env CODEX_OAUTH_CALLBACK_LISTEN_ADDR must use port 1455 for the OpenAI redirect URI"
                    .to_string(),
            );
        }

        let db_dsn = getenv_string("DB_DSN")
            .or_else(|| getenv_string("DATABASE_URL"))
            .unwrap_or_else(|| {
                let default_path = std::path::Path::new("./data/faro.sqlite");
                let legacy_path = std::path::Path::new("./data/little_gate.sqlite");
                if !default_path.exists() && legacy_path.exists() {
                    log::info!(
                        "using existing legacy database ./data/little_gate.sqlite (set DB_DSN explicitly to migrate to ./data/faro.sqlite)"
                    );
                    "sqlite://./data/little_gate.sqlite".to_string()
                } else {
                    "sqlite://./data/faro.sqlite".to_string()
                }
            });

        let db_max_connections = getenv_usize("DB_MAX_CONNECTIONS").unwrap_or(2) as u32;

        let admin_token = getenv_string("ADMIN_TOKEN").ok_or("missing env ADMIN_TOKEN")?;
        if admin_token.trim().is_empty() {
            return Err("env ADMIN_TOKEN is empty".to_string());
        }

        let master_key = getenv_string("MASTER_KEY").unwrap_or_else(|| {
            log::warn!("env MASTER_KEY not set; falling back to ADMIN_TOKEN (not recommended for production)");
            admin_token.clone()
        });

        let inject_include_usage = getenv_bool("INJECT_INCLUDE_USAGE").unwrap_or(true);
        let endpoint_selector_strategy =
            getenv_endpoint_selector_strategy("ENDPOINT_SELECTOR_STRATEGY")
                .unwrap_or(EndpointSelectorStrategy::Weighted);
        let circuit_breaker_failure_threshold =
            getenv_u32("CIRCUIT_BREAKER_FAILURE_THRESHOLD").unwrap_or(3);
        let circuit_breaker_open_ms =
            getenv_u64("CIRCUIT_BREAKER_OPEN_MS").unwrap_or(30_000) as i64;

        let api_key_cache_ttl =
            Duration::from_millis(getenv_u64("API_KEY_CACHE_TTL_MS").unwrap_or(30_000));
        let api_key_cache_max_entries = getenv_usize("API_KEY_CACHE_MAX_ENTRIES")
            .unwrap_or(2_048)
            .max(1);
        let upstream_cache_ttl =
            Duration::from_millis(getenv_u64("UPSTREAM_CACHE_TTL_MS").unwrap_or(2_000));
        let upstream_cache_stale_grace =
            Duration::from_millis(getenv_u64("UPSTREAM_CACHE_STALE_GRACE_MS").unwrap_or(30_000));

        let max_request_bytes = getenv_usize("MAX_REQUEST_BYTES").unwrap_or(4 * 1024 * 1024);
        let legacy_max_response_bytes = getenv_usize("MAX_RESPONSE_BYTES");
        let usage_capture_bytes = getenv_usize("USAGE_CAPTURE_BYTES")
            .or(legacy_max_response_bytes)
            .unwrap_or(64 * 1024)
            .max(1);
        let usage_capture_tail_bytes = getenv_usize("USAGE_CAPTURE_TAIL_BYTES")
            .unwrap_or_else(|| (usage_capture_bytes / 2).max(1))
            .min(usage_capture_bytes);
        let log_queue_capacity = getenv_usize("LOG_QUEUE_CAPACITY").unwrap_or(256);
        let stats_flush_interval =
            Duration::from_millis(getenv_u64("STATS_FLUSH_INTERVAL_MS").unwrap_or(5_000));

        // Upstream timeouts: keep bounded so failover/circuit-breaker can engage.
        let upstream_connect_timeout = Duration::from_millis(
            getenv_u64("UPSTREAM_CONNECT_TIMEOUT_MS")
                .unwrap_or(2_000)
                .max(100),
        );
        let upstream_pool_idle_timeout = Duration::from_millis(
            getenv_u64("UPSTREAM_POOL_IDLE_TIMEOUT_MS")
                .unwrap_or(30_000)
                .max(1_000),
        );
        let upstream_pool_max_idle_per_host =
            getenv_usize("UPSTREAM_POOL_MAX_IDLE_PER_HOST").unwrap_or(8);
        let upstream_request_timeout = Duration::from_millis(
            getenv_u64("UPSTREAM_REQUEST_TIMEOUT_MS")
                .unwrap_or(120_000)
                .max(1_000),
        );
        let responses_input_tokens_uris = getenv_string("RESPONSES_INPUT_TOKENS_BASE_URLS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|base| !base.is_empty())
            .map(|base| {
                crate::upstream_url::build_upstream_uri(base, "/responses/input_tokens")
                    .map_err(|error| format!("env RESPONSES_INPUT_TOKENS_BASE_URLS: {error}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let affinity_ttl = Duration::from_millis(
            getenv_u64("SESSION_AFFINITY_TTL_MS")
                .unwrap_or(30 * 60 * 1_000)
                .max(1_000),
        );
        let affinity_max_entries = getenv_usize("SESSION_AFFINITY_MAX_ENTRIES")
            .unwrap_or(10_000)
            .max(1);
        let stream_preflight_timeout = Duration::from_millis(
            getenv_u64("UPSTREAM_FIRST_EVENT_TIMEOUT_MS")
                .unwrap_or(60_000)
                .max(1_000),
        );
        let stream_preflight_max_bytes = getenv_usize("UPSTREAM_FIRST_EVENT_MAX_BYTES")
            .unwrap_or(64 * 1024)
            .max(1_024);
        let rate_limit_fallback_cooldown = Duration::from_millis(
            getenv_u64("UPSTREAM_RATE_LIMIT_FALLBACK_COOLDOWN_MS")
                .unwrap_or(30_000)
                .max(1_000),
        );
        // A streaming response may keep sending frames forever. Bound the whole
        // stream so one slow request cannot occupy a target indefinitely.
        let upstream_stream_max = Duration::from_millis(
            getenv_u64("UPSTREAM_STREAM_MAX_MS")
                .unwrap_or(300_000)
                .max(1_000),
        );
        // A quota reset applied on the OpenAI side is invisible to the cached
        // snapshot, so never trust an exhausted snapshot for longer than this.
        let codex_quota_block_cap_ms = getenv_u64("CODEX_QUOTA_BLOCK_CAP_MS")
            .unwrap_or(60_000)
            .max(1_000) as i64;

        let request_log_retention_days = getenv_u32("REQUEST_LOG_RETENTION_DAYS").unwrap_or(30);
        let stats_daily_retention_days = getenv_u32("STATS_DAILY_RETENTION_DAYS").unwrap_or(400);
        let retention_cleanup_interval = Duration::from_millis(
            getenv_u64("RETENTION_CLEANUP_INTERVAL_MS")
                .unwrap_or(6 * 60 * 60 * 1_000)
                .max(1_000),
        );
        let retention_delete_batch = getenv_usize("RETENTION_DELETE_BATCH")
            .unwrap_or(2_000)
            .max(1);
        let request_log_archive_enabled =
            getenv_bool("REQUEST_LOG_ARCHIVE_ENABLED").unwrap_or(false);
        let request_log_archive_dir = getenv_string("REQUEST_LOG_ARCHIVE_DIR")
            .unwrap_or_else(|| "./data/archive/request_logs".to_string());
        let request_log_archive_compress =
            getenv_bool("REQUEST_LOG_ARCHIVE_COMPRESS").unwrap_or(false);
        let static_dir = getenv_string("STATIC_DIR").unwrap_or_else(|| "./static".to_string());
        let outbound_proxy_url = if let Some(raw) = getenv_string("OUTBOUND_PROXY_URL") {
            match crate::upstream::validate_proxy_url(&raw)? {
                Some(ref val) if val.eq_ignore_ascii_case("direct") => {
                    return Err(
                        "env OUTBOUND_PROXY_URL cannot be 'direct'; leave empty to disable"
                            .to_string(),
                    );
                }
                other => other,
            }
        } else {
            ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"]
                .into_iter()
                .find_map(getenv_string)
                .and_then(|raw| match crate::upstream::validate_proxy_url(&raw) {
                    Ok(Some(val)) if !val.eq_ignore_ascii_case("direct") => Some(val),
                    Ok(_) => None,
                    Err(err) => {
                        log::warn!("ignoring invalid environment proxy URL: {err}");
                        None
                    }
                })
        };

        Ok(Self {
            listen_addr,
            codex_oauth_callback_listen_addr,
            db_dsn,
            db_max_connections,
            admin_token,
            master_key,
            inject_include_usage,
            endpoint_selector_strategy,
            circuit_breaker_failure_threshold,
            circuit_breaker_open_ms,
            api_key_cache_ttl,
            api_key_cache_max_entries,
            upstream_cache_ttl,
            upstream_cache_stale_grace,
            max_request_bytes,
            usage_capture_bytes,
            usage_capture_tail_bytes,
            log_queue_capacity,
            stats_flush_interval,
            upstream_connect_timeout,
            upstream_pool_idle_timeout,
            upstream_pool_max_idle_per_host,
            upstream_request_timeout,
            responses_input_tokens_uris,
            affinity_ttl,
            affinity_max_entries,
            stream_preflight_timeout,
            stream_preflight_max_bytes,
            rate_limit_fallback_cooldown,
            upstream_stream_max,
            codex_quota_block_cap_ms,
            request_log_retention_days,
            stats_daily_retention_days,
            retention_cleanup_interval,
            retention_delete_batch,
            request_log_archive_enabled,
            request_log_archive_dir,
            request_log_archive_compress,
            static_dir,
            outbound_proxy_url,
        })
    }
}

fn getenv_string(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn getenv_parse<T: std::str::FromStr>(key: &str) -> Option<Result<T, String>> {
    getenv_string(key).map(|raw| {
        raw.parse::<T>()
            .map_err(|_| format!("invalid env {key}: {raw}"))
    })
}

fn getenv_bool(key: &str) -> Option<bool> {
    let raw = getenv_string(key)?;
    match raw.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "y" | "on" => Some(true),
        "0" | "false" | "no" | "n" | "off" => Some(false),
        _ => None,
    }
}

fn getenv_endpoint_selector_strategy(key: &str) -> Option<EndpointSelectorStrategy> {
    let raw = getenv_string(key)?;
    EndpointSelectorStrategy::parse(&raw)
}

fn getenv_u64(key: &str) -> Option<u64> {
    getenv_string(key)?.parse::<u64>().ok()
}

fn getenv_u32(key: &str) -> Option<u32> {
    getenv_string(key)?.parse::<u32>().ok()
}

fn getenv_usize(key: &str) -> Option<usize> {
    getenv_string(key)?.parse::<usize>().ok()
}
