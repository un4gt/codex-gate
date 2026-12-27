use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use parking_lot::Mutex;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::Serialize;

use crate::health::{CircuitState, summarize_provider_health};
use crate::pricing::{PricingEvaluation, PricingStatus};
use crate::state::SharedState;
use crate::types::{ApiFormat, Usage};
use crate::util;

pub enum FailoverKind {
    Endpoint,
    Key,
    Generic,
}

#[derive(Default)]
struct ApiCounters {
    ok_total: AtomicU64,
    error_total: AtomicU64,
    duration_ms_sum: AtomicU64,
    duration_ms_count: AtomicU64,
    input_tokens_total: AtomicU64,
    output_tokens_total: AtomicU64,
    cache_read_tokens_total: AtomicU64,
    cache_write_tokens_total: AtomicU64,
    reasoning_tokens_total: AtomicU64,
    pricing_priced_total: AtomicU64,
    pricing_unpriced_total: AtomicU64,
    pricing_usage_missing_total: AtomicU64,
    cost_in_micro_usd_total: AtomicU64,
    cost_out_micro_usd_total: AtomicU64,
    cost_total_micro_usd_total: AtomicU64,
}

#[derive(Clone, Copy, Default)]
struct ApiCountersSnapshot {
    ok_total: u64,
    error_total: u64,
    duration_ms_sum: u64,
    duration_ms_count: u64,
    input_tokens_total: u64,
    output_tokens_total: u64,
    cache_read_tokens_total: u64,
    cache_write_tokens_total: u64,
    reasoning_tokens_total: u64,
    pricing_priced_total: u64,
    pricing_unpriced_total: u64,
    pricing_usage_missing_total: u64,
    cost_in_micro_usd_total: u64,
    cost_out_micro_usd_total: u64,
    cost_total_micro_usd_total: u64,
}

impl ApiCounters {
    fn snapshot(&self) -> ApiCountersSnapshot {
        ApiCountersSnapshot {
            ok_total: self.ok_total.load(Ordering::Relaxed),
            error_total: self.error_total.load(Ordering::Relaxed),
            duration_ms_sum: self.duration_ms_sum.load(Ordering::Relaxed),
            duration_ms_count: self.duration_ms_count.load(Ordering::Relaxed),
            input_tokens_total: self.input_tokens_total.load(Ordering::Relaxed),
            output_tokens_total: self.output_tokens_total.load(Ordering::Relaxed),
            cache_read_tokens_total: self.cache_read_tokens_total.load(Ordering::Relaxed),
            cache_write_tokens_total: self.cache_write_tokens_total.load(Ordering::Relaxed),
            reasoning_tokens_total: self.reasoning_tokens_total.load(Ordering::Relaxed),
            pricing_priced_total: self.pricing_priced_total.load(Ordering::Relaxed),
            pricing_unpriced_total: self.pricing_unpriced_total.load(Ordering::Relaxed),
            pricing_usage_missing_total: self.pricing_usage_missing_total.load(Ordering::Relaxed),
            cost_in_micro_usd_total: self.cost_in_micro_usd_total.load(Ordering::Relaxed),
            cost_out_micro_usd_total: self.cost_out_micro_usd_total.load(Ordering::Relaxed),
            cost_total_micro_usd_total: self.cost_total_micro_usd_total.load(Ordering::Relaxed),
        }
    }
}

pub struct Metrics {
    started_at_ms: i64,
    inflight_requests: AtomicI64,
    upstream_attempts_total: AtomicU64,
    telemetry_dropped_total: AtomicU64,
    failover_endpoint_total: AtomicU64,
    failover_key_total: AtomicU64,
    failover_generic_total: AtomicU64,
    affinity_hit_total: AtomicU64,
    affinity_miss_total: AtomicU64,
    affinity_migration_total: AtomicU64,
    provider_selection_total: AtomicU64,
    provider_switch_total: AtomicU64,
    provider_capacity_skip_total: AtomicU64,
    quota_cooldown_skip_total: AtomicU64,
    provider_breaker_open_total: AtomicU64,
    provider_breaker_probe_total: AtomicU64,
    provider_breaker_reset_total: AtomicU64,
    chat: ApiCounters,
    responses: ApiCounters,
    messages: ApiCounters,
    gemini: ApiCounters,
    recent_window: Mutex<VecDeque<(i64, u64)>>,
}

#[derive(Clone, Copy)]
pub struct RequestMetric<'a> {
    pub http_status: Option<i32>,
    pub error_type: Option<&'a str>,
    pub duration_ms: Option<i64>,
    pub usage: Usage,
    pub pricing: PricingEvaluation,
}

impl Metrics {
    pub fn new() -> Self {
        Self {
            started_at_ms: util::now_ms(),
            inflight_requests: AtomicI64::new(0),
            upstream_attempts_total: AtomicU64::new(0),
            telemetry_dropped_total: AtomicU64::new(0),
            failover_endpoint_total: AtomicU64::new(0),
            failover_key_total: AtomicU64::new(0),
            failover_generic_total: AtomicU64::new(0),
            affinity_hit_total: AtomicU64::new(0),
            affinity_miss_total: AtomicU64::new(0),
            affinity_migration_total: AtomicU64::new(0),
            provider_selection_total: AtomicU64::new(0),
            provider_switch_total: AtomicU64::new(0),
            provider_capacity_skip_total: AtomicU64::new(0),
            quota_cooldown_skip_total: AtomicU64::new(0),
            provider_breaker_open_total: AtomicU64::new(0),
            provider_breaker_probe_total: AtomicU64::new(0),
            provider_breaker_reset_total: AtomicU64::new(0),
            chat: ApiCounters::default(),
            responses: ApiCounters::default(),
            messages: ApiCounters::default(),
            gemini: ApiCounters::default(),
            recent_window: Mutex::new(VecDeque::new()),
        }
    }

    pub fn inflight_guard(self: &Arc<Self>) -> InflightGuard {
        self.inflight_requests.fetch_add(1, Ordering::Relaxed);
        InflightGuard {
            metrics: self.clone(),
        }
    }

    pub fn record_upstream_attempt(&self) {
        self.upstream_attempts_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_telemetry_dropped(&self) {
        self.telemetry_dropped_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_affinity_lookup(&self, hit: bool) {
        let counter = if hit {
            &self.affinity_hit_total
        } else {
            &self.affinity_miss_total
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_affinity_migration(&self) {
        self.affinity_migration_total
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_provider_selection(&self, switched: bool) {
        self.provider_selection_total
            .fetch_add(1, Ordering::Relaxed);
        if switched {
            self.provider_switch_total.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_provider_capacity_skip(&self) {
        self.provider_capacity_skip_total
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_quota_cooldown_skip(&self) {
        self.quota_cooldown_skip_total
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_provider_breaker_open(&self) {
        self.provider_breaker_open_total
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_provider_breaker_probe(&self) {
        self.provider_breaker_probe_total
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_provider_breaker_reset(&self) {
        self.provider_breaker_reset_total
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn live_snapshot(&self) -> MetricsLiveSnapshot {
        let chat = self.chat.snapshot();
        let responses = self.responses.snapshot();
        let messages = self.messages.snapshot();
        let gemini = self.gemini.snapshot();
        let (live_rpm, live_tpm) = self.live_window_rates(util::now_ms());
        MetricsLiveSnapshot {
            started_at_ms: self.started_at_ms,
            inflight_requests: self.inflight_requests.load(Ordering::Relaxed),
            live_rpm,
            live_tpm,
            upstream_attempts_total: self.upstream_attempts_total.load(Ordering::Relaxed),
            telemetry_dropped_total: self.telemetry_dropped_total.load(Ordering::Relaxed),
            failover_endpoint_total: self.failover_endpoint_total.load(Ordering::Relaxed),
            failover_key_total: self.failover_key_total.load(Ordering::Relaxed),
            failover_generic_total: self.failover_generic_total.load(Ordering::Relaxed),
            chat: ApiCountersPublicSnapshot::from(chat),
            responses: ApiCountersPublicSnapshot::from(responses),
            messages: ApiCountersPublicSnapshot::from(messages),
            gemini: ApiCountersPublicSnapshot::from(gemini),
        }
    }

    fn record_recent_window(&self, now_ms: i64, tokens: u64) {
        let cutoff = now_ms.saturating_sub(60_000);
        let mut guard = self.recent_window.lock();
        while guard.front().is_some_and(|(ts, _)| *ts < cutoff) {
            guard.pop_front();
        }
        guard.push_back((now_ms, tokens));
        if guard.len() > 100_000 {
            guard.pop_front();
        }
    }

    fn live_window_rates(&self, now_ms: i64) -> (u64, u64) {
        let cutoff = now_ms.saturating_sub(60_000);
        let mut guard = self.recent_window.lock();
        while guard.front().is_some_and(|(ts, _)| *ts < cutoff) {
            guard.pop_front();
        }
        let rpm = guard.len() as u64;
        let tpm = guard
            .iter()
            .map(|(_, t)| *t)
            .fold(0u64, u64::saturating_add);
        (rpm, tpm)
    }

    pub fn record_failover(&self, kind: FailoverKind) {
        match kind {
            FailoverKind::Endpoint => {
                self.failover_endpoint_total.fetch_add(1, Ordering::Relaxed);
            }
            FailoverKind::Key => {
                self.failover_key_total.fetch_add(1, Ordering::Relaxed);
            }
            FailoverKind::Generic => {
                self.failover_generic_total.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn record_request(&self, api_format: ApiFormat, metric: RequestMetric<'_>) {
        let target = match api_format {
            ApiFormat::ChatCompletions => &self.chat,
            ApiFormat::Responses => &self.responses,
            ApiFormat::AnthropicMessages => &self.messages,
            ApiFormat::Gemini => &self.gemini,
        };
        let tokens = metric.usage.input_tokens.max(0) as u64
            + metric.usage.output_tokens.max(0) as u64
            + metric.usage.cache_read_input_tokens.max(0) as u64
            + metric.usage.cache_creation_input_tokens.max(0) as u64;
        self.record_recent_window(util::now_ms(), tokens);
        Self::record_request_inner(target, metric);
    }

    pub fn record_request_str(&self, api_format: &str, metric: RequestMetric<'_>) {
        let target = if api_format == "responses" {
            &self.responses
        } else if api_format == "messages" {
            &self.messages
        } else if api_format == "gemini" {
            &self.gemini
        } else {
            &self.chat
        };
        let tokens = metric.usage.input_tokens.max(0) as u64
            + metric.usage.output_tokens.max(0) as u64
            + metric.usage.cache_read_input_tokens.max(0) as u64
            + metric.usage.cache_creation_input_tokens.max(0) as u64;
        self.record_recent_window(util::now_ms(), tokens);
        Self::record_request_inner(target, metric);
    }

    fn record_request_inner(target: &ApiCounters, metric: RequestMetric<'_>) {
        let ok = metric.http_status.unwrap_or(500) < 400 && metric.error_type.is_none();
        if ok {
            target.ok_total.fetch_add(1, Ordering::Relaxed);
        } else {
            target.error_total.fetch_add(1, Ordering::Relaxed);
        }

        if let Some(duration_ms) = metric.duration_ms.filter(|value| *value >= 0) {
            target
                .duration_ms_sum
                .fetch_add(duration_ms as u64, Ordering::Relaxed);
            target.duration_ms_count.fetch_add(1, Ordering::Relaxed);
        }

        target
            .input_tokens_total
            .fetch_add(metric.usage.input_tokens.max(0) as u64, Ordering::Relaxed);
        target
            .output_tokens_total
            .fetch_add(metric.usage.output_tokens.max(0) as u64, Ordering::Relaxed);
        target.cache_read_tokens_total.fetch_add(
            metric.usage.cache_read_input_tokens.max(0) as u64,
            Ordering::Relaxed,
        );
        target.cache_write_tokens_total.fetch_add(
            metric.usage.cache_creation_input_tokens.max(0) as u64,
            Ordering::Relaxed,
        );
        target.reasoning_tokens_total.fetch_add(
            metric.usage.reasoning_output_tokens.max(0) as u64,
            Ordering::Relaxed,
        );

        match metric.pricing.status {
            PricingStatus::Priced => {
                target.pricing_priced_total.fetch_add(1, Ordering::Relaxed);
            }
            PricingStatus::Unpriced => {
                target
                    .pricing_unpriced_total
                    .fetch_add(1, Ordering::Relaxed);
            }
            PricingStatus::UsageMissing => {
                target
                    .pricing_usage_missing_total
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
        if let Some(cost) = metric.pricing.cost {
            let cost_total = cost.input_usd + cost.output_usd;
            target
                .cost_in_micro_usd_total
                .fetch_add(decimal_to_micro_units(cost.input_usd), Ordering::Relaxed);
            target
                .cost_out_micro_usd_total
                .fetch_add(decimal_to_micro_units(cost.output_usd), Ordering::Relaxed);
            target
                .cost_total_micro_usd_total
                .fetch_add(decimal_to_micro_units(cost_total), Ordering::Relaxed);
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct ApiCountersPublicSnapshot {
    pub ok_total: u64,
    pub error_total: u64,
    pub duration_ms_sum: u64,
    pub duration_ms_count: u64,
    pub input_tokens_total: u64,
    pub output_tokens_total: u64,
    pub cache_read_tokens_total: u64,
    pub cache_write_tokens_total: u64,
    pub reasoning_tokens_total: u64,
    pub pricing_priced_total: u64,
    pub pricing_unpriced_total: u64,
    pub pricing_usage_missing_total: u64,
    pub cost_in_micro_usd_total: u64,
    pub cost_out_micro_usd_total: u64,
    pub cost_total_micro_usd_total: u64,
}

impl From<ApiCountersSnapshot> for ApiCountersPublicSnapshot {
    fn from(value: ApiCountersSnapshot) -> Self {
        Self {
            ok_total: value.ok_total,
            error_total: value.error_total,
            duration_ms_sum: value.duration_ms_sum,
            duration_ms_count: value.duration_ms_count,
            input_tokens_total: value.input_tokens_total,
            output_tokens_total: value.output_tokens_total,
            cache_read_tokens_total: value.cache_read_tokens_total,
            cache_write_tokens_total: value.cache_write_tokens_total,
            reasoning_tokens_total: value.reasoning_tokens_total,
            pricing_priced_total: value.pricing_priced_total,
            pricing_unpriced_total: value.pricing_unpriced_total,
            pricing_usage_missing_total: value.pricing_usage_missing_total,
            cost_in_micro_usd_total: value.cost_in_micro_usd_total,
            cost_out_micro_usd_total: value.cost_out_micro_usd_total,
            cost_total_micro_usd_total: value.cost_total_micro_usd_total,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct MetricsLiveSnapshot {
    pub started_at_ms: i64,
    pub inflight_requests: i64,
    pub live_rpm: u64,
    pub live_tpm: u64,
    pub upstream_attempts_total: u64,
    pub telemetry_dropped_total: u64,
    pub failover_endpoint_total: u64,
    pub failover_key_total: u64,
    pub failover_generic_total: u64,
    pub chat: ApiCountersPublicSnapshot,
    pub responses: ApiCountersPublicSnapshot,
    pub messages: ApiCountersPublicSnapshot,
    pub gemini: ApiCountersPublicSnapshot,
}

pub struct InflightGuard {
    metrics: Arc<Metrics>,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.metrics
            .inflight_requests
            .fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct EntityStateCounts {
    disabled: u64,
    closed: u64,
    half_open: u64,
    open: u64,
    available: u64,
}

pub async fn render_prometheus(state: &SharedState) -> String {
    let chat = state.metrics.chat.snapshot();
    let responses = state.metrics.responses.snapshot();
    let messages = state.metrics.messages.snapshot();
    let gemini = state.metrics.gemini.snapshot();
    let db_ready = state.db.ping().await.is_ok();
    let now_ms = util::now_ms();
    let memory = state.system_status.memory_snapshot();

    let mut provider_counts = EntityStateCounts::default();
    let mut key_counts = EntityStateCounts::default();
    let mut endpoint_counts = EntityStateCounts::default();
    let mut upstream_config_loaded = false;

    if let Ok(snapshot) = state
        .caches
        .upstream
        .get(&state.db, &state.config.master_key)
        .await
    {
        upstream_config_loaded = true;

        for provider in &snapshot.providers {
            if !provider.enabled {
                provider_counts.disabled += 1;
                continue;
            }
            let endpoints = snapshot
                .endpoints_by_provider
                .get(&provider.id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let keys = snapshot
                .keys_by_provider
                .get(&provider.id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let summary = summarize_provider_health(
                endpoints,
                keys,
                &state.endpoint_health,
                &state.upstream_key_health,
                now_ms,
            );
            add_state_count(&mut provider_counts, summary.state, summary.available);
        }

        for keys in snapshot.keys_by_provider.values() {
            for key in keys {
                if !key.enabled {
                    key_counts.disabled += 1;
                    continue;
                }
                let view = state.upstream_key_health.snapshot(key.id, now_ms);
                add_state_count(&mut key_counts, view.state, view.available);
            }
        }

        for endpoints in snapshot.endpoints_by_provider.values() {
            for endpoint in endpoints {
                if !endpoint.enabled {
                    endpoint_counts.disabled += 1;
                    continue;
                }
                let view = state.endpoint_health.snapshot(endpoint.id, now_ms);
                add_state_count(&mut endpoint_counts, view.state, view.available);
            }
        }
    }

    let mut out = String::with_capacity(4096);
    out.push_str("# HELP faro_started_at_seconds Gateway process start time in Unix seconds.\n");
    out.push_str("# TYPE faro_started_at_seconds gauge\n");
    out.push_str(&format!(
        "faro_started_at_seconds {}\n",
        state.metrics.started_at_ms as f64 / 1000.0
    ));

    out.push_str("# HELP faro_db_ready Database readiness probe result.\n");
    out.push_str("# TYPE faro_db_ready gauge\n");
    out.push_str(&format!("faro_db_ready {}\n", if db_ready { 1 } else { 0 }));

    out.push_str("# HELP faro_upstream_snapshot_loaded Upstream config snapshot loaded successfully on scrape.\n");
    out.push_str("# TYPE faro_upstream_snapshot_loaded gauge\n");
    out.push_str(&format!(
        "faro_upstream_snapshot_loaded {}\n",
        if upstream_config_loaded { 1 } else { 0 }
    ));

    out.push_str("# HELP faro_inflight_requests Current in-flight proxy requests.\n");
    out.push_str("# TYPE faro_inflight_requests gauge\n");
    out.push_str(&format!(
        "faro_inflight_requests {}\n",
        state.metrics.inflight_requests.load(Ordering::Relaxed)
    ));

    if let Some(rss_bytes) = util::process_resident_memory_bytes() {
        out.push_str("# HELP faro_process_resident_memory_bytes Resident memory used by the gateway process in bytes.\n");
        out.push_str("# TYPE faro_process_resident_memory_bytes gauge\n");
        out.push_str(&format!(
            "faro_process_resident_memory_bytes {}\n",
            rss_bytes
        ));
    }

    if let Some(used_bytes) = memory.used_bytes {
        out.push_str("# HELP faro_system_memory_working_set_bytes Memory in active use after excluding reclaimable inactive file cache.\n");
        out.push_str("# TYPE faro_system_memory_working_set_bytes gauge\n");
        out.push_str(&format!(
            "faro_system_memory_working_set_bytes{{scope=\"{}\"}} {}\n",
            memory.scope, used_bytes
        ));
    }
    if let Some(current_bytes) = memory.current_bytes {
        out.push_str("# HELP faro_system_memory_current_bytes Raw memory charged to the cgroup, including reclaimable file cache.\n");
        out.push_str("# TYPE faro_system_memory_current_bytes gauge\n");
        out.push_str(&format!(
            "faro_system_memory_current_bytes{{scope=\"{}\"}} {}\n",
            memory.scope, current_bytes
        ));
    }
    if let Some(reclaimable_bytes) = memory.reclaimable_bytes {
        out.push_str("# HELP faro_system_memory_reclaimable_bytes Inactive file cache excluded from the working set.\n");
        out.push_str("# TYPE faro_system_memory_reclaimable_bytes gauge\n");
        out.push_str(&format!(
            "faro_system_memory_reclaimable_bytes{{scope=\"{}\"}} {}\n",
            memory.scope, reclaimable_bytes
        ));
    }

    out.push_str(
        "# HELP faro_upstream_attempts_total Total upstream attempts issued by the proxy.\n",
    );
    out.push_str("# TYPE faro_upstream_attempts_total counter\n");
    out.push_str(&format!(
        "faro_upstream_attempts_total {}\n",
        state
            .metrics
            .upstream_attempts_total
            .load(Ordering::Relaxed)
    ));

    out.push_str("# HELP faro_telemetry_dropped_total Total telemetry events dropped without blocking proxy requests.\n");
    out.push_str("# TYPE faro_telemetry_dropped_total counter\n");
    out.push_str(&format!(
        "faro_telemetry_dropped_total {}\n",
        state
            .metrics
            .telemetry_dropped_total
            .load(Ordering::Relaxed)
    ));

    out.push_str("# HELP faro_failovers_total Total same-request failover continuations before response streaming starts.\n");
    out.push_str("# TYPE faro_failovers_total counter\n");
    out.push_str(&format!(
        "faro_failovers_total{{scope=\"endpoint\"}} {}\n",
        state
            .metrics
            .failover_endpoint_total
            .load(Ordering::Relaxed)
    ));
    out.push_str(&format!(
        "faro_failovers_total{{scope=\"key\"}} {}\n",
        state.metrics.failover_key_total.load(Ordering::Relaxed)
    ));
    out.push_str(&format!(
        "faro_failovers_total{{scope=\"generic\"}} {}\n",
        state.metrics.failover_generic_total.load(Ordering::Relaxed)
    ));

    out.push_str("# HELP faro_affinity_total Session affinity lookups and migrations.\n");
    out.push_str("# TYPE faro_affinity_total counter\n");
    out.push_str(&format!(
        "faro_affinity_total{{result=\"hit\"}} {}\n",
        state.metrics.affinity_hit_total.load(Ordering::Relaxed)
    ));
    out.push_str(&format!(
        "faro_affinity_total{{result=\"miss\"}} {}\n",
        state.metrics.affinity_miss_total.load(Ordering::Relaxed)
    ));
    out.push_str(&format!(
        "faro_affinity_total{{result=\"migration\"}} {}\n",
        state
            .metrics
            .affinity_migration_total
            .load(Ordering::Relaxed)
    ));
    out.push_str("# HELP faro_provider_routing_total Provider routing decisions.\n");
    out.push_str("# TYPE faro_provider_routing_total counter\n");
    for (result, value) in [
        (
            "selection",
            state
                .metrics
                .provider_selection_total
                .load(Ordering::Relaxed),
        ),
        (
            "switch",
            state.metrics.provider_switch_total.load(Ordering::Relaxed),
        ),
        (
            "capacity_skip",
            state
                .metrics
                .provider_capacity_skip_total
                .load(Ordering::Relaxed),
        ),
        (
            "quota_skip",
            state
                .metrics
                .quota_cooldown_skip_total
                .load(Ordering::Relaxed),
        ),
        (
            "breaker_open",
            state
                .metrics
                .provider_breaker_open_total
                .load(Ordering::Relaxed),
        ),
        (
            "breaker_probe",
            state
                .metrics
                .provider_breaker_probe_total
                .load(Ordering::Relaxed),
        ),
        (
            "breaker_reset",
            state
                .metrics
                .provider_breaker_reset_total
                .load(Ordering::Relaxed),
        ),
    ] {
        out.push_str(&format!(
            "faro_provider_routing_total{{result=\"{result}\"}} {value}\n"
        ));
    }

    write_api_metrics(&mut out, "chat_completions", chat);
    write_api_metrics(&mut out, "responses", responses);
    write_api_metrics(&mut out, "messages", messages);
    write_api_metrics(&mut out, "gemini", gemini);

    write_state_metrics(&mut out, "faro_provider_health_total", &provider_counts);
    write_state_metrics(&mut out, "faro_upstream_key_health_total", &key_counts);
    write_state_metrics(&mut out, "faro_endpoint_health_total", &endpoint_counts);

    out
}

fn add_state_count(counts: &mut EntityStateCounts, state: CircuitState, available: bool) {
    if available {
        counts.available += 1;
    }
    match state {
        CircuitState::Closed => counts.closed += 1,
        CircuitState::HalfOpen => counts.half_open += 1,
        CircuitState::Open => counts.open += 1,
    }
}

fn write_api_metrics(out: &mut String, api_format: &str, snapshot: ApiCountersSnapshot) {
    out.push_str(
        "# HELP faro_requests_total Total completed proxy requests by API format and result.\n",
    );
    out.push_str("# TYPE faro_requests_total counter\n");
    out.push_str(&format!(
        "faro_requests_total{{api_format=\"{}\",result=\"ok\"}} {}\n",
        api_format, snapshot.ok_total
    ));
    out.push_str(&format!(
        "faro_requests_total{{api_format=\"{}\",result=\"error\"}} {}\n",
        api_format, snapshot.error_total
    ));

    out.push_str("# HELP faro_request_duration_ms_sum Sum of completed proxy request durations in milliseconds.\n");
    out.push_str("# TYPE faro_request_duration_ms_sum counter\n");
    out.push_str(&format!(
        "faro_request_duration_ms_sum{{api_format=\"{}\"}} {}\n",
        api_format, snapshot.duration_ms_sum
    ));

    out.push_str(
        "# HELP faro_request_duration_ms_count Count of completed proxy request durations.\n",
    );
    out.push_str("# TYPE faro_request_duration_ms_count counter\n");
    out.push_str(&format!(
        "faro_request_duration_ms_count{{api_format=\"{}\"}} {}\n",
        api_format, snapshot.duration_ms_count
    ));

    out.push_str(
        "# HELP faro_tokens_total Aggregated token counters by API format and token kind.\n",
    );
    out.push_str("# TYPE faro_tokens_total counter\n");
    out.push_str(&format!(
        "faro_tokens_total{{api_format=\"{}\",kind=\"input\"}} {}\n",
        api_format, snapshot.input_tokens_total
    ));
    out.push_str(&format!(
        "faro_tokens_total{{api_format=\"{}\",kind=\"output\"}} {}\n",
        api_format, snapshot.output_tokens_total
    ));
    out.push_str(&format!(
        "faro_tokens_total{{api_format=\"{}\",kind=\"cache_read\"}} {}\n",
        api_format, snapshot.cache_read_tokens_total
    ));
    out.push_str(&format!(
        "faro_tokens_total{{api_format=\"{}\",kind=\"cache_write\"}} {}\n",
        api_format, snapshot.cache_write_tokens_total
    ));
    out.push_str(&format!(
        "faro_tokens_total{{api_format=\"{}\",kind=\"reasoning\"}} {}\n",
        api_format, snapshot.reasoning_tokens_total
    ));

    out.push_str(
        "# HELP faro_pricing_requests_total Completed requests by pricing coverage status.\n",
    );
    out.push_str("# TYPE faro_pricing_requests_total counter\n");
    out.push_str(&format!(
        "faro_pricing_requests_total{{api_format=\"{}\",status=\"priced\"}} {}\n",
        api_format, snapshot.pricing_priced_total
    ));
    out.push_str(&format!(
        "faro_pricing_requests_total{{api_format=\"{}\",status=\"unpriced\"}} {}\n",
        api_format, snapshot.pricing_unpriced_total
    ));
    out.push_str(&format!(
        "faro_pricing_requests_total{{api_format=\"{}\",status=\"usage_missing\"}} {}\n",
        api_format, snapshot.pricing_usage_missing_total
    ));

    out.push_str(
        "# HELP faro_cost_usd_total Aggregated request cost in USD by API format and direction.\n",
    );
    out.push_str("# TYPE faro_cost_usd_total counter\n");
    out.push_str(&format!(
        "faro_cost_usd_total{{api_format=\"{}\",kind=\"in\"}} {:.6}\n",
        api_format,
        micro_units_to_usd(snapshot.cost_in_micro_usd_total)
    ));
    out.push_str(&format!(
        "faro_cost_usd_total{{api_format=\"{}\",kind=\"out\"}} {:.6}\n",
        api_format,
        micro_units_to_usd(snapshot.cost_out_micro_usd_total)
    ));
    out.push_str(&format!(
        "faro_cost_usd_total{{api_format=\"{}\",kind=\"total\"}} {:.6}\n",
        api_format,
        micro_units_to_usd(snapshot.cost_total_micro_usd_total)
    ));
}

fn write_state_metrics(out: &mut String, metric_name: &str, counts: &EntityStateCounts) {
    out.push_str(&format!(
        "# HELP {} Runtime health counts by circuit state.\n",
        metric_name
    ));
    out.push_str(&format!("# TYPE {} gauge\n", metric_name));
    out.push_str(&format!(
        "{}{{state=\"closed\"}} {}\n",
        metric_name, counts.closed
    ));
    out.push_str(&format!(
        "{}{{state=\"half_open\"}} {}\n",
        metric_name, counts.half_open
    ));
    out.push_str(&format!(
        "{}{{state=\"open\"}} {}\n",
        metric_name, counts.open
    ));
    out.push_str(&format!(
        "{}{{state=\"disabled\"}} {}\n",
        metric_name, counts.disabled
    ));
    out.push_str(&format!(
        "{}{{state=\"available\"}} {}\n",
        metric_name, counts.available
    ));
}

fn decimal_to_micro_units(value: Decimal) -> u64 {
    let scaled = (value * Decimal::from(1_000_000u64)).round_dp(0);
    scaled.to_u64().unwrap_or(0)
}

fn micro_units_to_usd(value: u64) -> f64 {
    value as f64 / 1_000_000.0
}
