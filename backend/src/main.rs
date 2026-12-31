mod admin;
mod affinity;
mod anthropic;
mod api_key_usage;
mod cache;
mod cli_auth;
mod codex_catalog;
mod codex_oauth;
mod codex_oauth_callback;
mod codex_version;
mod config;
mod config_backup;
mod crypto;
mod db;
mod encrypted_content;
mod gemini;
mod health;
mod http;
mod key_rotation;
mod log_archive;
mod messages_via_chat;
mod messages_via_responses;
mod metrics;
mod notification;
mod openai;
mod price_sync;
mod pricing;
mod provider_runtime;
mod proxy;
mod receipt;
mod request_overrides;
mod resilience;
mod response_events;
mod responses_ids;
mod responses_lite;
mod responses_via_chat;
mod responses_ws;
mod routing_availability;
mod runtime_settings;
mod selector;
mod state;
mod system_status;
mod telemetry;
mod types;
mod upstream;
mod upstream_url;
mod util;

use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use hyper::header::{CACHE_CONTROL, CONTENT_TYPE};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as H12AutoBuilder;
use tokio::net::TcpListener;

use crate::http::HttpResponse;
use crate::state::{AppState, SharedState};

#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(all(feature = "jemalloc", not(feature = "mimalloc")))]
#[global_allocator]
static GLOBAL_ALLOCATOR: jemallocator::Jemalloc = jemallocator::Jemalloc;

#[cfg(not(any(feature = "mimalloc", feature = "jemalloc")))]
#[global_allocator]
static GLOBAL_ALLOCATOR: std::alloc::System = std::alloc::System;

async fn handle(
    req: Request<hyper::body::Incoming>,
    state: SharedState,
) -> Result<HttpResponse, Infallible> {
    let path = req.uri().path();

    if req.method() == hyper::Method::GET && path == "/healthz" {
        return Ok(crate::http::text(StatusCode::OK, "ok\n"));
    }
    if req.method() == hyper::Method::GET && path == "/readyz" {
        let ready = state.db.ping().await.is_ok();
        return Ok(if ready {
            crate::http::text(StatusCode::OK, "ready\n")
        } else {
            crate::http::text(StatusCode::SERVICE_UNAVAILABLE, "not ready\n")
        });
    }
    if req.method() == hyper::Method::GET && path == "/metrics" {
        let body = crate::metrics::render_prometheus(&state).await;
        let response = Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")
            .body(crate::http::full(Bytes::from(body), None))
            .expect("metrics response builder");
        return Ok(response);
    }

    if req.method() == hyper::Method::POST && path == "/api/v1/cli-auth/exchange" {
        return Ok(crate::cli_auth::handle_exchange(req, state).await);
    }

    if path.starts_with("/api/v1/") {
        return Ok(crate::admin::handle(req, state).await);
    }

    if path.starts_with("/v1/") || path.starts_with("/v1beta/") {
        return Ok(crate::proxy::handle(req, state).await);
    }

    Ok(serve_static(req, state).await)
}

fn sanitize_static_path(raw_path: &str) -> Option<PathBuf> {
    let trimmed = raw_path.trim_start_matches('/');
    if trimmed.is_empty() {
        return Some(PathBuf::new());
    }

    let mut out = PathBuf::new();
    for component in Path::new(trimmed).components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(out)
}

fn guess_content_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
    {
        "html" => "text/html; charset=utf-8",
        "js" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "ico" => "image/x-icon",
        "txt" => "text/plain; charset=utf-8",
        "map" => "application/json; charset=utf-8",
        "webp" => "image/webp",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn cache_control_for(path: &Path) -> &'static str {
    if matches!(
        path.extension().and_then(|value| value.to_str()),
        Some("html")
    ) {
        "no-cache"
    } else {
        "public, max-age=31536000, immutable"
    }
}

fn static_response(path: &Path, body: Bytes) -> HttpResponse {
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, guess_content_type(path))
        .header(CACHE_CONTROL, cache_control_for(path))
        .body(crate::http::full(body, None))
        .expect("static response builder")
}

async fn serve_static(req: Request<hyper::body::Incoming>, state: SharedState) -> HttpResponse {
    if req.method() != hyper::Method::GET && req.method() != hyper::Method::HEAD {
        return crate::http::json_error(StatusCode::NOT_FOUND, "not found");
    }

    let base_dir = PathBuf::from(&state.config.static_dir);
    let request_path = req.uri().path();
    if request_path == "/access" || request_path.starts_with("/access/") {
        return crate::http::json_error(StatusCode::NOT_FOUND, "not found");
    }

    let Some(safe_path) = sanitize_static_path(request_path) else {
        return crate::http::json_error(StatusCode::BAD_REQUEST, "invalid path");
    };

    let wants_index = request_path == "/" || request_path.ends_with('/');
    let requested_file = if wants_index {
        base_dir.join("index.html")
    } else {
        base_dir.join(&safe_path)
    };

    let candidate = match tokio::fs::metadata(&requested_file).await {
        Ok(meta) if meta.is_file() => Some(requested_file),
        _ => None,
    };

    let file_to_serve = match candidate {
        Some(path) => path,
        None if !request_path.contains('.') => base_dir.join("index.html"),
        None => return crate::http::json_error(StatusCode::NOT_FOUND, "not found"),
    };

    match tokio::fs::read(&file_to_serve).await {
        Ok(bytes) => {
            let body = if req.method() == hyper::Method::HEAD {
                Bytes::new()
            } else {
                Bytes::from(bytes)
            };
            static_response(&file_to_serve, body)
        }
        Err(err) if file_to_serve.ends_with("index.html") => {
            log::warn!(
                "static index missing at {}: {}",
                file_to_serve.display(),
                err
            );
            crate::http::json_error(StatusCode::NOT_FOUND, "not found")
        }
        Err(err) => {
            log::warn!(
                "failed to read static asset {}: {}",
                file_to_serve.display(),
                err
            );
            crate::http::json_error(StatusCode::NOT_FOUND, "not found")
        }
    }
}

fn build_tokio_runtime() -> Result<tokio::runtime::Runtime, std::io::Error> {
    let default_workers = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 4))
        .unwrap_or(2);
    let worker_threads = std::env::var("TOKIO_WORKER_THREADS")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|&count| count > 0)
        .unwrap_or(default_workers);

    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads)
        .thread_stack_size(768 * 1024)
        .max_blocking_threads(16)
        .enable_all()
        .build()
}

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let runtime = build_tokio_runtime()?;
    runtime.block_on(async_main())
}

async fn async_main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let config = config::Config::from_env().map_err(|e| format!("config error: {e}"))?;

    if config.db_dsn.starts_with("sqlite:") {
        let _ = tokio::fs::create_dir_all("./data").await;
    }
    let _ = tokio::fs::create_dir_all(&config.static_dir).await;
    if config.request_log_archive_enabled {
        let _ = tokio::fs::create_dir_all(&config.request_log_archive_dir).await;
    }

    let db = db::Database::connect(&config.db_dsn, config.db_max_connections).await?;
    db.migrate().await?;

    let caches = cache::Caches::new(
        config.api_key_cache_ttl,
        config.upstream_cache_ttl,
        config.upstream_cache_stale_grace,
        config.api_key_cache_max_entries,
    );

    let retention = telemetry::RetentionPolicy::new(
        config.request_log_retention_days,
        config.stats_daily_retention_days,
        config.retention_cleanup_interval,
        config.retention_delete_batch,
        config.request_log_archive_enabled,
        config.request_log_archive_dir.clone(),
        config.request_log_archive_compress,
    );
    let telemetry = telemetry::Telemetry::start(
        db.clone(),
        config.stats_flush_interval,
        config.log_queue_capacity,
        retention,
    )
    .await?;
    let upstream = upstream::new_upstream_client(
        config.upstream_connect_timeout,
        config.upstream_pool_idle_timeout,
        config.upstream_pool_max_idle_per_host,
    )
    .map_err(|e| format!("upstream client: {e}"))?;
    let endpoint_health = Arc::new(health::EndpointHealthBook::new(
        config.circuit_breaker_failure_threshold,
        config.circuit_breaker_open_ms,
    ));
    let upstream_key_health = Arc::new(health::UpstreamKeyHealthBook::new(
        config.circuit_breaker_failure_threshold,
        config.circuit_breaker_open_ms,
    ));
    let key_rotation = Arc::new(key_rotation::KeyRotationBook::new());
    let affinity = Arc::new(affinity::AffinityBook::new(
        config.affinity_ttl,
        config.affinity_max_entries,
    ));
    let provider_runtime = Arc::new(provider_runtime::ProviderRuntimeBook::new());
    let quota = Arc::new(provider_runtime::QuotaBook::new());
    let codex_oauth = codex_oauth::CodexOAuthManager::new();
    let cli_auth = cli_auth::CliAuthManager::new();

    let metrics = Arc::new(metrics::Metrics::new());
    let system_status = system_status::SystemStatusMonitor::new();
    let runtime_settings = runtime_settings::RuntimeSettings::load(&config, &db)
        .await
        .map_err(|e| format!("runtime settings: {e}"))?;
    let (notifications, notification_rx) = notification::NotificationHandle::new();
    let instance_id = util::new_ulid();
    let started_at_ms = util::now_ms();

    let state: SharedState = Arc::new(AppState {
        encrypted_content: encrypted_content::RecoveryBook::new(
            config.affinity_ttl,
            config.affinity_max_entries,
        ),
        config,
        db,
        caches,
        telemetry,
        upstream,
        endpoint_health,
        upstream_key_health,
        key_rotation,
        affinity,
        provider_runtime,
        quota,
        api_key_usage: Default::default(),
        cli_auth,
        codex_oauth,
        metrics,
        system_status,
        runtime_settings,
        notifications,
        instance_id,
        started_at_ms,
    });

    price_sync::spawn(state.clone());
    codex_version::spawn(state.clone());
    notification::spawn(state.clone(), notification_rx);
    codex_oauth_callback::spawn(state.clone());
    util::trim_allocator_memory();

    let addr: SocketAddr = state.config.listen_addr;
    log::info!("listening on {}", addr);

    let listener = TcpListener::bind(addr).await?;

    loop {
        let (stream, peer) = listener.accept().await?;
        let io = TokioIo::new(stream);
        let state = state.clone();

        tokio::task::spawn(async move {
            let svc = service_fn(move |req| handle(req, state.clone()));
            if let Err(err) = H12AutoBuilder::new(TokioExecutor::new())
                .serve_connection_with_upgrades(io, svc)
                .await
            {
                log::warn!("error serving connection from {}: {}", peer, err);
            }
        });
    }
}
