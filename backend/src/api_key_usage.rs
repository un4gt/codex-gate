use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Weak};

use chrono::Datelike;
use hyper::StatusCode;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::db::Database;
use crate::pricing::{PricedCost, total_input_tokens};
use crate::types::{ApiKeyAuth, Usage};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ApiKeyLimit {
    Tokens(i64),
    CostUsd(#[serde(with = "rust_decimal::serde::str")] Decimal),
}

impl ApiKeyLimit {
    pub fn is_positive(self) -> bool {
        match self {
            Self::Tokens(value) => value > 0,
            Self::CostUsd(value) => value > Decimal::ZERO,
        }
    }

    pub fn reached(self, usage: &ApiKeyUsage) -> bool {
        match self {
            Self::Tokens(value) => usage.total_tokens >= value,
            Self::CostUsd(value) => usage.cost_usd.is_some_and(|cost| cost >= value),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct ApiKeyPolicyLimits {
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub cost_5h_usd: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub cost_daily_usd: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub cost_weekly_usd: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub cost_monthly_usd: Option<Decimal>,
    #[serde(default)]
    pub rpm_limit: Option<i32>,
    #[serde(default)]
    pub max_concurrency: Option<i32>,
}

impl ApiKeyPolicyLimits {
    pub fn is_empty(&self) -> bool {
        self.cost_5h_usd.is_none()
            && self.cost_daily_usd.is_none()
            && self.cost_weekly_usd.is_none()
            && self.cost_monthly_usd.is_none()
            && self.rpm_limit.is_none()
            && self.max_concurrency.is_none()
    }

    pub fn has_windowed_cost_limit(&self) -> bool {
        self.cost_5h_usd.is_some()
            || self.cost_daily_usd.is_some()
            || self.cost_weekly_usd.is_some()
            || self.cost_monthly_usd.is_some()
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        let max_usd = Decimal::from(1_000_000);
        for amount in [
            self.cost_5h_usd,
            self.cost_daily_usd,
            self.cost_weekly_usd,
            self.cost_monthly_usd,
        ]
        .into_iter()
        .flatten()
        {
            if amount <= Decimal::ZERO || amount > max_usd {
                return Err("windowed cost limits must be greater than 0 and at most 1000000 USD");
            }
        }
        if self.rpm_limit.is_some_and(|v| !(1..=100_000).contains(&v)) {
            return Err("rpm_limit must be between 1 and 100000");
        }
        if self
            .max_concurrency
            .is_some_and(|v| !(1..=10_000).contains(&v))
        {
            return Err("max_concurrency must be between 1 and 10000");
        }
        Ok(())
    }

    pub fn reached_window(&self, spend: &ApiKeyWindowSpend) -> Option<WindowKind> {
        if self
            .cost_5h_usd
            .is_some_and(|limit| spend.spend_5h_usd >= limit)
        {
            return Some(WindowKind::Rolling5h);
        }
        if self
            .cost_daily_usd
            .is_some_and(|limit| spend.spend_daily_usd >= limit)
        {
            return Some(WindowKind::Daily);
        }
        if self
            .cost_weekly_usd
            .is_some_and(|limit| spend.spend_weekly_usd >= limit)
        {
            return Some(WindowKind::Weekly);
        }
        if self
            .cost_monthly_usd
            .is_some_and(|limit| spend.spend_monthly_usd >= limit)
        {
            return Some(WindowKind::Monthly);
        }
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowKind {
    Rolling5h,
    Daily,
    Weekly,
    Monthly,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ApiKeyWindowSpend {
    #[serde(with = "rust_decimal::serde::str")]
    pub spend_5h_usd: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub spend_daily_usd: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub spend_weekly_usd: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub spend_monthly_usd: Decimal,
}

#[derive(Clone, Copy, Debug)]
pub struct WindowBoundaries {
    pub rolling_5h_ms: i64,
    pub daily_ms: i64,
    pub weekly_ms: i64,
    pub monthly_ms: i64,
}

impl WindowBoundaries {
    pub fn earliest_ms(&self) -> i64 {
        self.rolling_5h_ms
            .min(self.daily_ms)
            .min(self.weekly_ms)
            .min(self.monthly_ms)
    }
}

pub fn window_boundaries_ms(now_ms: i64) -> WindowBoundaries {
    let rolling_5h_ms = now_ms.saturating_sub(5 * 3_600_000);
    let dt = chrono::DateTime::from_timestamp_millis(now_ms)
        .unwrap_or_else(chrono::Utc::now)
        .with_timezone(&chrono_tz::Asia::Shanghai);
    let midnight_ms = |date: chrono::NaiveDate| -> i64 {
        date.and_hms_opt(0, 0, 0)
            .and_then(|t| t.and_local_timezone(chrono_tz::Asia::Shanghai).earliest())
            .map(|d| d.timestamp_millis())
            .unwrap_or(now_ms)
    };
    let today = dt.date_naive();
    let daily_ms = midnight_ms(today);
    let days_from_mon = i64::from(today.weekday().num_days_from_monday());
    let week_start = today - chrono::Duration::days(days_from_mon);
    let weekly_ms = midnight_ms(week_start);
    let month_start =
        chrono::NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today);
    let monthly_ms = midnight_ms(month_start);
    WindowBoundaries {
        rolling_5h_ms,
        daily_ms,
        weekly_ms,
        monthly_ms,
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct ApiKeyUsage {
    pub total_tokens: i64,
    pub observed_requests: i64,
    pub priced_tokens: i64,
    #[serde(with = "rust_decimal::serde::str_option")]
    pub cost_usd: Option<Decimal>,
}

impl ApiKeyUsage {
    pub fn tokens(usage: &Usage) -> i64 {
        total_input_tokens(usage).saturating_add(usage.output_tokens.max(0))
    }

    pub fn add_priced(&mut self, tokens: i64, cost: PricedCost) {
        self.priced_tokens = self.priced_tokens.saturating_add(tokens);
        let total = self.cost_usd.unwrap_or_default();
        self.cost_usd = Some(
            total
                .checked_add(cost.input_usd)
                .and_then(|value| value.checked_add(cost.output_usd))
                .unwrap_or(Decimal::MAX),
        );
    }
}

struct ConcurrencySlotGuard {
    key_id: i64,
    in_flight: Arc<parking_lot::Mutex<HashMap<i64, usize>>>,
}

impl Drop for ConcurrencySlotGuard {
    fn drop(&mut self) {
        let mut guard = self.in_flight.lock();
        if let Some(count) = guard.get_mut(&self.key_id) {
            if *count <= 1 {
                guard.remove(&self.key_id);
            } else {
                *count -= 1;
            }
        }
    }
}

pub struct ApiKeyUsagePermitInner {
    _lifetime_guard: Option<OwnedMutexGuard<()>>,
    _concurrency_guard: Option<ConcurrencySlotGuard>,
}

pub type ApiKeyUsagePermit = Arc<ApiKeyUsagePermitInner>;

#[derive(Default)]
pub struct ApiKeyUsageLimiter {
    active: parking_lot::Mutex<HashMap<i64, Weak<Mutex<()>>>>,
    in_flight: Arc<parking_lot::Mutex<HashMap<i64, usize>>>,
    rpm_windows: parking_lot::Mutex<HashMap<i64, VecDeque<i64>>>,
}

impl ApiKeyUsageLimiter {
    fn try_acquire_concurrency(
        &self,
        key_id: i64,
        max_concurrency: i32,
    ) -> Result<ConcurrencySlotGuard, KeyAdmissionError> {
        let limit = max_concurrency.max(1) as usize;
        let mut guard = self.in_flight.lock();
        let current = guard.entry(key_id).or_insert(0);
        if *current >= limit {
            return Err(KeyAdmissionError::ConcurrencyLimited);
        }
        *current += 1;
        Ok(ConcurrencySlotGuard {
            key_id,
            in_flight: self.in_flight.clone(),
        })
    }

    fn check_and_record_rpm(
        &self,
        key_id: i64,
        rpm_limit: i32,
        now_ms: i64,
    ) -> Result<(), KeyAdmissionError> {
        let limit = rpm_limit.max(1) as usize;
        let cutoff = now_ms.saturating_sub(60_000);
        let mut guard = self.rpm_windows.lock();
        let queue = guard.entry(key_id).or_default();
        while queue.front().is_some_and(|ts| *ts <= cutoff) {
            queue.pop_front();
        }
        if queue.len() >= limit {
            let oldest = queue.front().copied().unwrap_or(now_ms);
            let wait_ms = oldest
                .saturating_add(60_000)
                .saturating_sub(now_ms)
                .max(1_000);
            let retry_after_secs = ((wait_ms + 999) / 1_000).max(1) as u64;
            return Err(KeyAdmissionError::RpmLimited { retry_after_secs });
        }
        queue.push_back(now_ms);
        Ok(())
    }

    pub async fn admit(
        &self,
        db: &Database,
        key: &ApiKeyAuth,
    ) -> Result<Option<ApiKeyUsagePermit>, KeyAdmissionError> {
        let policy = key.policy_limits;
        let needs_db_gate = key.usage_limit.is_some() || policy.has_windowed_cost_limit();
        if !needs_db_gate && policy.rpm_limit.is_none() && policy.max_concurrency.is_none() {
            return Ok(None);
        }

        let concurrency_guard = match policy.max_concurrency {
            Some(max_conc) => Some(self.try_acquire_concurrency(key.id, max_conc)?),
            None => None,
        };

        let mut lifetime_guard = None;
        if needs_db_gate {
            let gate = {
                let mut active = self.active.lock();
                active.retain(|_, gate| gate.strong_count() > 0);
                active
                    .get(&key.id)
                    .and_then(Weak::upgrade)
                    .unwrap_or_else(|| {
                        let gate = Arc::new(Mutex::new(()));
                        active.insert(key.id, Arc::downgrade(&gate));
                        gate
                    })
            };
            let permit = gate.lock_owned().await;
            let now_ms = crate::util::now_ms();
            let (limit, usage) = db
                .get_live_api_key_usage(key.id, now_ms)
                .await
                .map_err(|error| {
                    log::error!("failed to check API key {} usage: {error}", key.id);
                    KeyAdmissionError::Unavailable
                })?
                .ok_or(KeyAdmissionError::Invalid)?;
            if limit.is_some_and(|limit| limit.reached(&usage)) {
                return Err(KeyAdmissionError::Exhausted);
            }
            if policy.has_windowed_cost_limit() {
                let spend = db
                    .get_api_key_window_spend(key.id, now_ms)
                    .await
                    .map_err(|error| {
                        log::error!("failed to check API key {} window spend: {error}", key.id);
                        KeyAdmissionError::Unavailable
                    })?;
                if let Some(window) = policy.reached_window(&spend) {
                    return Err(KeyAdmissionError::WindowLimitReached(window));
                }
            }
            if limit.is_some() || policy.has_windowed_cost_limit() {
                lifetime_guard = Some(permit);
            }
        }

        if let Some(rpm_limit) = policy.rpm_limit {
            self.check_and_record_rpm(key.id, rpm_limit, crate::util::now_ms())?;
        }

        if lifetime_guard.is_none() && concurrency_guard.is_none() {
            return Ok(None);
        }

        Ok(Some(Arc::new(ApiKeyUsagePermitInner {
            _lifetime_guard: lifetime_guard,
            _concurrency_guard: concurrency_guard,
        })))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAdmissionError {
    Exhausted,
    WindowLimitReached(WindowKind),
    RpmLimited { retry_after_secs: u64 },
    ConcurrencyLimited,
    Invalid,
    Unavailable,
}

impl KeyAdmissionError {
    pub fn status(self) -> StatusCode {
        match self {
            Self::Exhausted
            | Self::WindowLimitReached(_)
            | Self::RpmLimited { .. }
            | Self::ConcurrencyLimited => StatusCode::TOO_MANY_REQUESTS,
            Self::Invalid => StatusCode::UNAUTHORIZED,
            Self::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        }
    }

    pub fn retry_after_secs(self) -> Option<u64> {
        match self {
            Self::RpmLimited { retry_after_secs } => Some(retry_after_secs),
            Self::ConcurrencyLimited => Some(1),
            _ => None,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Exhausted => "api_key_limit_reached",
            Self::WindowLimitReached(WindowKind::Rolling5h) => "api_key_5h_limit_reached",
            Self::WindowLimitReached(WindowKind::Daily) => "api_key_daily_limit_reached",
            Self::WindowLimitReached(WindowKind::Weekly) => "api_key_weekly_limit_reached",
            Self::WindowLimitReached(WindowKind::Monthly) => "api_key_monthly_limit_reached",
            Self::RpmLimited { .. } => "api_key_rpm_limited",
            Self::ConcurrencyLimited => "api_key_concurrency_limited",
            Self::Invalid => "invalid_api_key",
            Self::Unavailable => "api_key_usage_unavailable",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Exhausted => "API key usage limit reached",
            Self::WindowLimitReached(WindowKind::Rolling5h) => "API key 5-hour cost limit reached",
            Self::WindowLimitReached(WindowKind::Daily) => "API key daily cost limit reached",
            Self::WindowLimitReached(WindowKind::Weekly) => "API key weekly cost limit reached",
            Self::WindowLimitReached(WindowKind::Monthly) => "API key monthly cost limit reached",
            Self::RpmLimited { .. } => "API key RPM rate limit exceeded",
            Self::ConcurrencyLimited => "API key max concurrency limit exceeded",
            Self::Invalid => "API key expired, disabled or removed",
            Self::Unavailable => "API key usage is unavailable",
        }
    }
}

pub async fn settle_api_key_usage(
    db: &Database,
    key_id: i64,
    usage: Usage,
    usage_observed: bool,
    cost: Option<PricedCost>,
) {
    if usage_observed
        && let Err(error) = db
            .add_api_key_usage(key_id, &usage, cost, crate::util::now_ms())
            .await
    {
        log::error!("failed to settle API key {key_id} usage: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpm_and_concurrency_guards_enforce_and_release_cleanly() {
        let limiter = ApiKeyUsageLimiter::default();
        let g1 = limiter.try_acquire_concurrency(7, 2).expect("slot 1");
        let g2 = limiter.try_acquire_concurrency(7, 2).expect("slot 2");
        assert_eq!(
            limiter.try_acquire_concurrency(7, 2).err(),
            Some(KeyAdmissionError::ConcurrencyLimited)
        );
        drop(g1);
        let g3 = limiter.try_acquire_concurrency(7, 2).expect("slot freed");
        drop((g2, g3));
        assert!(!limiter.in_flight.lock().contains_key(&7));

        let now = 1_000_000;
        assert!(limiter.check_and_record_rpm(7, 2, now).is_ok());
        assert!(limiter.check_and_record_rpm(7, 2, now + 10_000).is_ok());
        let err = limiter
            .check_and_record_rpm(7, 2, now + 20_000)
            .unwrap_err();
        assert!(matches!(
            err,
            KeyAdmissionError::RpmLimited {
                retry_after_secs: 40
            }
        ));
        // After oldest expires (> 60s), request succeeds again.
        assert!(limiter.check_and_record_rpm(7, 2, now + 60_001).is_ok());
    }

    #[test]
    fn window_boundaries_and_policy_checks_match_shanghai_calendar() {
        // 2026-08-19 02:00:00 +08:00 (Wednesday)
        let now_ms = 1_787_076_000_000;
        let b = window_boundaries_ms(now_ms);
        assert_eq!(b.rolling_5h_ms, now_ms - 5 * 3_600_000);
        assert_eq!(b.daily_ms, 1_787_068_800_000); // Wed 00:00 +08:00
        assert_eq!(b.weekly_ms, b.daily_ms - 2 * 86_400_000); // Mon 00:00 +08:00
        assert_eq!(b.monthly_ms, 1_785_513_600_000); // Aug 1 00:00 +08:00

        let policy = ApiKeyPolicyLimits {
            cost_5h_usd: Some(Decimal::from(5)),
            cost_daily_usd: Some(Decimal::from(10)),
            ..Default::default()
        };
        assert_eq!(
            policy.reached_window(&ApiKeyWindowSpend {
                spend_5h_usd: Decimal::from(5),
                ..Default::default()
            }),
            Some(WindowKind::Rolling5h)
        );
        assert_eq!(
            policy.reached_window(&ApiKeyWindowSpend {
                spend_5h_usd: Decimal::from(2),
                spend_daily_usd: Decimal::from(10),
                ..Default::default()
            }),
            Some(WindowKind::Daily)
        );
    }
}
