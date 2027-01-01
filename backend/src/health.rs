use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::RwLock;
use serde::Serialize;

use crate::types::{UpstreamEndpoint, UpstreamKey};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CircuitState {
    #[default]
    Closed,
    Open,
    HalfOpen,
}

#[derive(Clone, Debug, Serialize)]
pub struct RuntimeHealthView {
    pub state: CircuitState,
    pub available: bool,
    pub consecutive_failures: u32,
    pub success_count: u64,
    pub failure_count: u64,
    pub last_status: Option<i32>,
    pub last_error_type: Option<String>,
    pub last_error_message: Option<String>,
    pub latency_ewma_ms: Option<i64>,
    pub open_until_ms: Option<i64>,
    pub last_success_at_ms: Option<i64>,
    pub last_failure_at_ms: Option<i64>,
    pub updated_at_ms: Option<i64>,
}

pub type EndpointHealthView = RuntimeHealthView;
pub type UpstreamKeyHealthView = RuntimeHealthView;

impl Default for RuntimeHealthView {
    fn default() -> Self {
        Self {
            state: CircuitState::Closed,
            available: true,
            consecutive_failures: 0,
            success_count: 0,
            failure_count: 0,
            last_status: None,
            last_error_type: None,
            last_error_message: None,
            latency_ewma_ms: None,
            open_until_ms: None,
            last_success_at_ms: None,
            last_failure_at_ms: None,
            updated_at_ms: None,
        }
    }
}

#[derive(Clone, Debug)]
struct RuntimeHealthState {
    generation: u64,
    next_probe_id: u64,
    probe_owner: Option<u64>,
    probe_expires_at_ms: Option<i64>,
    consecutive_failures: u32,
    success_count: u64,
    failure_count: u64,
    last_status: Option<i32>,
    last_error_type: Option<String>,
    last_error_message: Option<String>,
    latency_ewma_ms: Option<f64>,
    open_until_ms: Option<i64>,
    deferred_until_ms: Option<i64>,
    last_success_at_ms: Option<i64>,
    last_failure_at_ms: Option<i64>,
    updated_at_ms: Option<i64>,
}

impl Default for RuntimeHealthState {
    fn default() -> Self {
        Self {
            generation: 1,
            next_probe_id: 0,
            probe_owner: None,
            probe_expires_at_ms: None,
            consecutive_failures: 0,
            success_count: 0,
            failure_count: 0,
            last_status: None,
            last_error_type: None,
            last_error_message: None,
            latency_ewma_ms: None,
            open_until_ms: None,
            deferred_until_ms: None,
            last_success_at_ms: None,
            last_failure_at_ms: None,
            updated_at_ms: None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct RuntimeHealthAttemptToken {
    generation: u64,
    probe_id: Option<u64>,
    breaker_enabled: bool,
    failure_threshold: u32,
    open_duration_ms: i64,
}

/// A half-open probe must not hold the only recovery slot for the whole
/// duration of a slow (possibly streaming) request.
const PROBE_LEASE_MS: i64 = 10_000;
const DUPLICATE_TRANSPORT_FAILURE_WINDOW_MS: i64 = 1_000;

pub struct RuntimeHealthBook {
    #[cfg(test)]
    failure_threshold: u32,
    #[cfg(test)]
    open_duration_ms: i64,
    ewma_alpha: f64,
    by_id: RwLock<HashMap<i64, RuntimeHealthState>>,
}

pub type EndpointHealthBook = RuntimeHealthBook;
pub type UpstreamKeyHealthBook = RuntimeHealthBook;

impl RuntimeHealthBook {
    pub fn new(failure_threshold: u32, open_duration_ms: i64) -> Self {
        #[cfg(not(test))]
        let _ = (failure_threshold, open_duration_ms);
        Self {
            #[cfg(test)]
            failure_threshold: failure_threshold.max(1),
            #[cfg(test)]
            open_duration_ms: open_duration_ms.max(1),
            ewma_alpha: 0.2,
            by_id: RwLock::new(HashMap::new()),
        }
    }

    pub fn snapshot(&self, id: i64, now_ms: i64) -> RuntimeHealthView {
        let guard = self.by_id.read();
        let Some(state) = guard.get(&id) else {
            return RuntimeHealthView::default();
        };
        Self::to_view(state, now_ms)
    }

    #[cfg(test)]
    pub fn try_begin_attempt(
        self: &Arc<Self>,
        id: i64,
        now_ms: i64,
    ) -> Option<RuntimeHealthAttemptGuard> {
        self.try_begin_attempt_with_policy(
            id,
            now_ms,
            true,
            self.failure_threshold,
            self.open_duration_ms,
        )
    }

    pub fn try_begin_attempt_with_policy(
        self: &Arc<Self>,
        id: i64,
        now_ms: i64,
        breaker_enabled: bool,
        failure_threshold: u32,
        open_duration_ms: i64,
    ) -> Option<RuntimeHealthAttemptGuard> {
        let mut guard = self.by_id.write();
        let state = guard.entry(id).or_default();
        if !breaker_enabled && state.deferred_until_ms.is_none_or(|until| until <= now_ms) {
            state.open_until_ms = None;
            state.probe_owner = None;
            state.probe_expires_at_ms = None;
        }
        let probe_id = match Self::state_kind(state, now_ms) {
            CircuitState::Closed => None,
            CircuitState::Open => return None,
            CircuitState::HalfOpen => {
                let lease_active = state.probe_owner.is_some()
                    && state
                        .probe_expires_at_ms
                        .is_some_and(|expires_at| expires_at > now_ms);
                if lease_active {
                    return None;
                }
                state.next_probe_id = state.next_probe_id.wrapping_add(1).max(1);
                state.probe_owner = Some(state.next_probe_id);
                state.probe_expires_at_ms = Some(now_ms.saturating_add(PROBE_LEASE_MS));
                state.updated_at_ms = Some(now_ms);
                Some(state.next_probe_id)
            }
        };
        Some(RuntimeHealthAttemptGuard {
            book: self.clone(),
            id,
            token: RuntimeHealthAttemptToken {
                generation: state.generation,
                probe_id,
                breaker_enabled,
                failure_threshold: failure_threshold.max(1),
                open_duration_ms: open_duration_ms.max(1),
            },
            active: true,
        })
    }

    fn finish_neutral(&self, id: i64, token: RuntimeHealthAttemptToken, now_ms: i64) {
        let mut guard = self.by_id.write();
        let Some(state) = guard.get_mut(&id) else {
            return;
        };
        if attempt_token_matches(state, token) && release_probe_owner(state, token) {
            state.updated_at_ms = Some(now_ms);
        }
    }

    fn finish_success(
        &self,
        id: i64,
        token: RuntimeHealthAttemptToken,
        status: Option<i32>,
        observed_latency_ms: Option<i64>,
        now_ms: i64,
    ) {
        let mut guard = self.by_id.write();
        let state = guard.entry(id).or_default();

        state.success_count = state.success_count.saturating_add(1);
        if let Some(latency_ms) = observed_latency_ms.filter(|value| *value >= 0) {
            state.latency_ewma_ms = Some(match state.latency_ewma_ms {
                Some(current) => {
                    current * (1.0 - self.ewma_alpha) + latency_ms as f64 * self.ewma_alpha
                }
                None => latency_ms as f64,
            });
        }
        if !attempt_token_matches(state, token) {
            // A concurrent in-flight request that finishes with a live 2xx/3xx
            // response after a speculative error proves the target is reachable;
            // heal error-based cooldowns without overriding explicit quota deferrals
            // or an active half-open probe lease.
            let is_live_2xx = status.is_some_and(|code| (200..400).contains(&code));
            let quota_deferred = state.deferred_until_ms.is_some_and(|until| until > now_ms);
            let current_kind = Self::state_kind(state, now_ms);
            let after_failure = state
                .last_failure_at_ms
                .is_none_or(|failed_at| now_ms >= failed_at);
            if is_live_2xx
                && !quota_deferred
                && current_kind != CircuitState::HalfOpen
                && after_failure
                && (state.consecutive_failures > 0 || state.open_until_ms.is_some())
            {
                state.consecutive_failures = 0;
                state.last_status = status;
                state.last_error_type = None;
                state.last_error_message = None;
                state.open_until_ms = None;
                state.last_success_at_ms = Some(now_ms);
                state.updated_at_ms = Some(now_ms);
                advance_generation(state);
            }
            return;
        }

        let previous_kind = Self::state_kind(state, now_ms);
        state.consecutive_failures = 0;
        state.last_status = status;
        state.last_error_type = None;
        state.last_error_message = None;
        state.open_until_ms = None;
        state.deferred_until_ms = None;
        state.last_success_at_ms = Some(now_ms);
        state.updated_at_ms = Some(now_ms);
        release_probe_owner(state, token);
        if previous_kind == CircuitState::HalfOpen {
            advance_generation(state);
        }
    }

    fn finish_failure(
        &self,
        id: i64,
        token: RuntimeHealthAttemptToken,
        status: Option<i32>,
        error_type: Option<&str>,
        error_message: Option<&str>,
        now_ms: i64,
    ) {
        let mut guard = self.by_id.write();
        let state = guard.entry(id).or_default();

        state.failure_count = state.failure_count.saturating_add(1);
        if !attempt_token_matches(state, token) {
            return;
        }

        let previous_kind = Self::state_kind(state, now_ms);
        let duplicate_transport_failure = error_type.is_some_and(|kind| {
            matches!(
                kind,
                "upstream_body_error" | "upstream_timeout" | "upstream_websocket_read_error"
            )
        }) && state.last_failure_at_ms.is_some_and(|last| {
            now_ms.saturating_sub(last) < DUPLICATE_TRANSPORT_FAILURE_WINDOW_MS
        });

        state.last_status = status;
        state.last_error_type = error_type.map(ToOwned::to_owned);
        state.last_error_message = error_message.map(ToOwned::to_owned);
        state.last_failure_at_ms = Some(now_ms);
        state.updated_at_ms = Some(now_ms);
        release_probe_owner(state, token);

        if !token.breaker_enabled {
            if !duplicate_transport_failure {
                state.consecutive_failures = state.consecutive_failures.saturating_add(1);
            }
            if state.deferred_until_ms.is_none_or(|until| until <= now_ms) {
                state.open_until_ms = None;
            }
            return;
        }
        if duplicate_transport_failure && previous_kind != CircuitState::HalfOpen {
            return;
        }

        let threshold = token.failure_threshold.max(1);
        state.consecutive_failures = state.consecutive_failures.saturating_add(1);
        if previous_kind == CircuitState::HalfOpen {
            state.consecutive_failures = state.consecutive_failures.max(threshold);
        }
        if state.consecutive_failures >= threshold {
            let reopen_count = state.consecutive_failures.saturating_sub(threshold) + 1;
            state.open_until_ms = Some(now_ms.saturating_add(crate::resilience::cooldown_ms(
                token.open_duration_ms,
                reopen_count,
            )));
            advance_generation(state);
        }
    }

    pub fn reset(&self, id: i64) {
        let mut guard = self.by_id.write();
        let state = guard.entry(id).or_default();
        advance_generation(state);
        state.consecutive_failures = 0;
        state.open_until_ms = None;
        state.deferred_until_ms = None;
        state.last_error_type = None;
        state.last_error_message = None;
    }

    /// Lower a deferred deadline so a long quota window cannot outlive the
    /// probe window. Raises nothing; `defer_until` owns extensions.
    pub fn clamp_open_until(&self, id: i64, until_ms: i64) {
        let mut guard = self.by_id.write();
        let Some(state) = guard.get_mut(&id) else {
            return;
        };
        if state
            .deferred_until_ms
            .is_some_and(|current| current > until_ms)
        {
            state.deferred_until_ms = Some(until_ms);
        }
        if state
            .open_until_ms
            .is_some_and(|current| current > until_ms)
        {
            state.open_until_ms = Some(until_ms);
            state.updated_at_ms = Some(crate::util::now_ms());
            advance_generation(state);
        }
    }

    pub fn defer_until(&self, id: i64, until_ms: i64) {
        let mut guard = self.by_id.write();
        let state = guard.entry(id).or_default();
        state.deferred_until_ms = Some(state.deferred_until_ms.unwrap_or(0).max(until_ms));
        state.open_until_ms = Some(state.open_until_ms.unwrap_or(0).max(until_ms));
        advance_generation(state);
    }

    fn to_view(state: &RuntimeHealthState, now_ms: i64) -> RuntimeHealthView {
        let state_kind = Self::state_kind(state, now_ms);
        RuntimeHealthView {
            state: state_kind,
            available: match state_kind {
                CircuitState::Closed => true,
                CircuitState::Open => false,
                CircuitState::HalfOpen => {
                    state.probe_owner.is_none()
                        || state
                            .probe_expires_at_ms
                            .is_none_or(|expires_at| expires_at <= now_ms)
                }
            },
            consecutive_failures: state.consecutive_failures,
            success_count: state.success_count,
            failure_count: state.failure_count,
            last_status: state.last_status,
            last_error_type: state.last_error_type.clone(),
            last_error_message: state.last_error_message.clone(),
            latency_ewma_ms: state.latency_ewma_ms.map(|value| value.round() as i64),
            open_until_ms: match state_kind {
                CircuitState::Open => state.open_until_ms,
                _ => None,
            },
            last_success_at_ms: state.last_success_at_ms,
            last_failure_at_ms: state.last_failure_at_ms,
            updated_at_ms: state.updated_at_ms,
        }
    }

    fn state_kind(state: &RuntimeHealthState, now_ms: i64) -> CircuitState {
        match state.open_until_ms {
            Some(open_until_ms) if open_until_ms > now_ms => CircuitState::Open,
            Some(_) => CircuitState::HalfOpen,
            None => CircuitState::Closed,
        }
    }
}

pub struct RuntimeHealthAttemptGuard {
    book: Arc<RuntimeHealthBook>,
    id: i64,
    token: RuntimeHealthAttemptToken,
    active: bool,
}

impl RuntimeHealthAttemptGuard {
    pub fn is_current(&self) -> bool {
        self.book
            .by_id
            .read()
            .get(&self.id)
            .is_some_and(|state| attempt_token_matches(state, self.token))
    }

    pub fn success(mut self, status: Option<i32>, observed_latency_ms: Option<i64>, now_ms: i64) {
        self.active = false;
        self.book
            .finish_success(self.id, self.token, status, observed_latency_ms, now_ms);
    }

    pub fn failure(
        mut self,
        status: Option<i32>,
        error_type: Option<&str>,
        error_message: Option<&str>,
        now_ms: i64,
    ) {
        self.active = false;
        self.book.finish_failure(
            self.id,
            self.token,
            status,
            error_type,
            error_message,
            now_ms,
        );
    }

    pub fn neutral(mut self, now_ms: i64) {
        self.active = false;
        self.book.finish_neutral(self.id, self.token, now_ms);
    }
}

impl Drop for RuntimeHealthAttemptGuard {
    fn drop(&mut self) {
        if self.active {
            self.book
                .finish_neutral(self.id, self.token, crate::util::now_ms());
            self.active = false;
        }
    }
}

fn attempt_token_matches(state: &RuntimeHealthState, token: RuntimeHealthAttemptToken) -> bool {
    state.generation == token.generation
        && token
            .probe_id
            .is_none_or(|probe_id| state.probe_owner == Some(probe_id))
}

fn release_probe_owner(state: &mut RuntimeHealthState, token: RuntimeHealthAttemptToken) -> bool {
    if token
        .probe_id
        .is_some_and(|probe_id| state.probe_owner == Some(probe_id))
    {
        state.probe_owner = None;
        state.probe_expires_at_ms = None;
        return true;
    }
    false
}

fn advance_generation(state: &mut RuntimeHealthState) {
    state.generation = state.generation.wrapping_add(1).max(1);
    state.probe_owner = None;
    state.probe_expires_at_ms = None;
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct HealthCounts {
    pub total: u32,
    pub disabled: u32,
    pub closed: u32,
    pub half_open: u32,
    pub open: u32,
    pub available: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProviderHealthView {
    pub state: CircuitState,
    pub available: bool,
    pub consecutive_failures: u32,
    pub success_count: u64,
    pub failure_count: u64,
    pub last_status: Option<i32>,
    pub last_error_type: Option<String>,
    pub last_error_message: Option<String>,
    pub latency_ewma_ms: Option<i64>,
    pub open_until_ms: Option<i64>,
    pub last_success_at_ms: Option<i64>,
    pub last_failure_at_ms: Option<i64>,
    pub updated_at_ms: Option<i64>,
    pub endpoint_counts: HealthCounts,
    pub key_counts: HealthCounts,
}

impl Default for ProviderHealthView {
    fn default() -> Self {
        Self {
            state: CircuitState::Closed,
            available: false,
            consecutive_failures: 0,
            success_count: 0,
            failure_count: 0,
            last_status: None,
            last_error_type: None,
            last_error_message: None,
            latency_ewma_ms: None,
            open_until_ms: None,
            last_success_at_ms: None,
            last_failure_at_ms: None,
            updated_at_ms: None,
            endpoint_counts: HealthCounts::default(),
            key_counts: HealthCounts::default(),
        }
    }
}

pub fn summarize_provider_health(
    endpoints: &[UpstreamEndpoint],
    keys: &[UpstreamKey],
    endpoint_health: &EndpointHealthBook,
    key_health: &UpstreamKeyHealthBook,
    now_ms: i64,
) -> ProviderHealthView {
    let (endpoint_counts, endpoint_views) = summarize_children(
        endpoints,
        |item| item.id,
        |item| item.enabled,
        endpoint_health,
        now_ms,
    );
    let (key_counts, key_views) = summarize_children(
        keys,
        |item| item.id,
        |item| item.enabled,
        key_health,
        now_ms,
    );

    let available = endpoint_counts.available > 0 && key_counts.available > 0;
    let state = if !available {
        CircuitState::Open
    } else if endpoint_counts.closed > 0 && key_counts.closed > 0 {
        CircuitState::Closed
    } else {
        CircuitState::HalfOpen
    };

    let mut provider = ProviderHealthView {
        state,
        available,
        consecutive_failures: endpoint_views
            .iter()
            .chain(key_views.iter())
            .map(|view| view.consecutive_failures)
            .max()
            .unwrap_or(0),
        success_count: endpoint_views
            .iter()
            .chain(key_views.iter())
            .map(|view| view.success_count)
            .sum(),
        failure_count: endpoint_views
            .iter()
            .chain(key_views.iter())
            .map(|view| view.failure_count)
            .sum(),
        last_status: None,
        last_error_type: None,
        last_error_message: None,
        latency_ewma_ms: endpoint_views
            .iter()
            .filter_map(|view| view.latency_ewma_ms)
            .min(),
        open_until_ms: endpoint_views
            .iter()
            .chain(key_views.iter())
            .filter_map(|view| view.open_until_ms)
            .max(),
        last_success_at_ms: endpoint_views
            .iter()
            .chain(key_views.iter())
            .filter_map(|view| view.last_success_at_ms)
            .max(),
        last_failure_at_ms: endpoint_views
            .iter()
            .chain(key_views.iter())
            .filter_map(|view| view.last_failure_at_ms)
            .max(),
        updated_at_ms: endpoint_views
            .iter()
            .chain(key_views.iter())
            .filter_map(|view| view.updated_at_ms)
            .max(),
        endpoint_counts,
        key_counts,
    };

    if let Some(latest) = endpoint_views
        .iter()
        .chain(key_views.iter())
        .filter(|view| view.updated_at_ms.is_some())
        .max_by_key(|view| view.updated_at_ms.unwrap_or_default())
    {
        provider.last_status = latest.last_status;
        provider.last_error_type = latest.last_error_type.clone();
        provider.last_error_message = latest.last_error_message.clone();
    }

    provider
}

fn summarize_children<T, FId, FEnabled>(
    items: &[T],
    id: FId,
    enabled: FEnabled,
    book: &RuntimeHealthBook,
    now_ms: i64,
) -> (HealthCounts, Vec<RuntimeHealthView>)
where
    FId: Fn(&T) -> i64,
    FEnabled: Fn(&T) -> bool,
{
    let mut counts = HealthCounts::default();
    let mut views = Vec::new();

    for item in items {
        counts.total = counts.total.saturating_add(1);
        if !enabled(item) {
            counts.disabled = counts.disabled.saturating_add(1);
            continue;
        }

        let view = book.snapshot(id(item), now_ms);
        if view.available {
            counts.available = counts.available.saturating_add(1);
        }
        match view.state {
            CircuitState::Closed => counts.closed = counts.closed.saturating_add(1),
            CircuitState::HalfOpen => counts.half_open = counts.half_open.saturating_add(1),
            CircuitState::Open => counts.open = counts.open.saturating_add(1),
        }
        views.push(view);
    }

    (counts, views)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_open_probe_lease_expires_so_other_requests_can_recover() {
        let book = Arc::new(RuntimeHealthBook::new(1, 30_000));
        book.try_begin_attempt(7, 0)
            .unwrap()
            .failure(Some(503), None, None, 0);
        let probe_at = 30_000;
        let probe = book
            .try_begin_attempt(7, probe_at)
            .expect("half-open probe");
        assert!(
            book.try_begin_attempt(7, probe_at + PROBE_LEASE_MS - 1)
                .is_none()
        );
        let fallback = book
            .try_begin_attempt(7, probe_at + PROBE_LEASE_MS)
            .expect("lease expired");
        let view = book.snapshot(7, probe_at + PROBE_LEASE_MS + 1);
        assert_eq!(view.state, CircuitState::HalfOpen);
        assert!(!view.available);
        // The stale probe must not release the newer lease.
        probe.success(Some(200), None, probe_at + PROBE_LEASE_MS + 2);
        assert!(!book.snapshot(7, probe_at + PROBE_LEASE_MS + 3).available);
        drop(fallback);
        assert!(book.snapshot(7, probe_at + PROBE_LEASE_MS + 4).available);
    }

    #[test]
    fn circuit_opens_only_at_threshold_and_recovers_via_single_probe_or_live_2xx() {
        let book = Arc::new(RuntimeHealthBook::new(3, 30_000));
        // Failures 1 and 2 are below threshold=3 and must NOT lock out other agents.
        for t in [0_i64, 10] {
            book.try_begin_attempt(7, t).unwrap().failure(
                Some(503),
                Some("server_error"),
                Some("transient"),
                t,
            );
            let snap = book.snapshot(7, t + 1);
            assert_eq!(snap.state, CircuitState::Closed);
            assert!(snap.available);
            assert_eq!(snap.open_until_ms, None);
        }

        let concurrent_agent = book.try_begin_attempt(7, 15).unwrap();
        assert!(concurrent_agent.is_current());

        // Failure 3 reaches threshold=3 and opens for 30_000 ms.
        book.try_begin_attempt(7, 20).unwrap().failure(
            Some(503),
            Some("server_error"),
            Some("down"),
            20,
        );
        assert_eq!(book.snapshot(7, 21).open_until_ms, Some(30_020));
        assert!(!concurrent_agent.is_current());
        assert!(book.try_begin_attempt(7, 29_999).is_none());

        // A live 200 OK finishing on a concurrent request heals the speculative open state.
        concurrent_agent.success(Some(200), Some(18), 25);
        assert_eq!(book.snapshot(7, 26).state, CircuitState::Closed);
        assert_eq!(book.snapshot(7, 26).consecutive_failures, 0);

        // Re-trip 3 times and verify exponential backoff across failed half-open probes.
        for t in [100_i64, 110, 120] {
            book.try_begin_attempt(7, t)
                .unwrap()
                .failure(Some(503), None, None, t);
        }
        assert_eq!(book.snapshot(7, 121).open_until_ms, Some(30_120));
        let mut now = 30_120;
        for cooldown in [60_000, 120_000, 240_000, 300_000, 300_000] {
            let probe = book.try_begin_attempt(7, now).unwrap();
            assert!(probe.is_current());
            assert!(book.try_begin_attempt(7, now).is_none());
            probe.failure(Some(503), None, None, now);
            assert_eq!(book.snapshot(7, now).open_until_ms, Some(now + cooldown));
            now += cooldown;
        }
        book.try_begin_attempt(7, now)
            .unwrap()
            .success(Some(200), None, now);
        assert_eq!(book.snapshot(7, now).state, CircuitState::Closed);
        assert_eq!(book.snapshot(7, now).consecutive_failures, 0);
    }

    #[test]
    fn disabled_breaker_and_duplicate_multiplexed_transport_bursts_do_not_open() {
        let book = Arc::new(RuntimeHealthBook::new(3, 30_000));
        for _ in 0..4 {
            book.try_begin_attempt(9, 1_000).unwrap().failure(
                Some(200),
                Some("upstream_body_error"),
                Some("h2 reset"),
                1_000,
            );
        }
        let view = book.snapshot(9, 1_001);
        assert_eq!(view.consecutive_failures, 1);
        assert!(view.available);

        for t in [2_000_i64, 3_000, 4_000, 5_000] {
            book.try_begin_attempt_with_policy(11, t, false, 2, 30_000)
                .unwrap()
                .failure(Some(502), Some("server_error"), Some("down"), t);
        }
        let disabled_view = book.snapshot(11, 5_001);
        assert_eq!(disabled_view.state, CircuitState::Closed);
        assert!(disabled_view.available);
    }

    #[test]
    fn quota_cooldown_keeps_late_success_from_releasing_probe() {
        let book = Arc::new(RuntimeHealthBook::new(3, 30_000));
        let stale = book.try_begin_attempt(7, 0).unwrap();
        book.defer_until(7, 900_000);
        stale.success(Some(200), None, 1);
        assert!(!book.snapshot(7, 899_999).available);
        let probe = book.try_begin_attempt(7, 900_000).unwrap();
        assert!(!book.snapshot(7, 900_000).available);
        probe.success(Some(200), None, 900_001);
        assert!(book.snapshot(7, 900_002).available);
    }

    #[test]
    fn old_result_should_not_release_a_new_half_open_probe() {
        let book = Arc::new(RuntimeHealthBook::new(1, 30));
        let old_attempt = book.try_begin_attempt(7, 50).expect("old closed attempt");
        book.try_begin_attempt(7, 51)
            .expect("opening attempt")
            .failure(Some(503), Some("upstream_error"), Some("failed"), 51);
        let current_probe = book
            .try_begin_attempt(7, 30_051)
            .expect("current half-open probe");

        old_attempt.success(Some(200), Some(10), 30_052);

        assert!(!book.snapshot(7, 30_052).available);
        drop(current_probe);
        assert!(book.snapshot(7, 30_053).available);
    }
}
