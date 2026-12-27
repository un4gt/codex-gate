use std::sync::Arc;

use crate::affinity::AffinityBook;
use crate::cache::Caches;
use crate::cli_auth::CliAuthManager;
use crate::codex_oauth::CodexOAuthManager;
use crate::config::Config;
use crate::db::Database;
use crate::health::{EndpointHealthBook, UpstreamKeyHealthBook};
use crate::key_rotation::KeyRotationBook;
use crate::metrics::Metrics;
use crate::notification::NotificationHandle;
use crate::provider_runtime::{ProviderRuntimeBook, QuotaBook};
use crate::runtime_settings::RuntimeSettings;
use crate::system_status::SystemStatusMonitor;
use crate::telemetry::Telemetry;
use crate::upstream::UpstreamClient;

pub struct AppState {
    pub config: Config,
    pub db: Database,
    pub caches: Caches,
    pub telemetry: Telemetry,
    pub upstream: UpstreamClient,
    pub endpoint_health: Arc<EndpointHealthBook>,
    pub upstream_key_health: Arc<UpstreamKeyHealthBook>,
    pub key_rotation: Arc<KeyRotationBook>,
    pub affinity: Arc<AffinityBook>,
    pub encrypted_content: crate::encrypted_content::RecoveryBook,
    pub provider_runtime: Arc<ProviderRuntimeBook>,
    pub quota: Arc<QuotaBook>,
    pub api_key_usage: crate::api_key_usage::ApiKeyUsageLimiter,
    pub cli_auth: CliAuthManager,
    pub codex_oauth: CodexOAuthManager,
    pub metrics: Arc<Metrics>,
    pub system_status: SystemStatusMonitor,
    pub runtime_settings: RuntimeSettings,
    pub notifications: NotificationHandle,
    pub instance_id: String,
    pub started_at_ms: i64,
}

pub type SharedState = Arc<AppState>;
