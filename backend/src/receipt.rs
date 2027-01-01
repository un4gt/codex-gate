use std::collections::{BTreeMap, HashMap};

use chrono::NaiveDate;
use chrono_tz::Tz;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::admin::reconcile_unpriced_usage;
use crate::db::DbError;

use crate::pricing::PriceVersion;
use crate::state::SharedState;
use crate::types::{StatsUsageBreakdownRow, Usage};
mod render;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct ReceiptTotals {
    requests: i64,
    failed: i64,
    missing_usage: i64,
    unpriced: i64,
    input: i64,
    output: i64,
    cache_read: i64,
    cache_write: i64,
    #[serde(with = "rust_decimal::serde::str")]
    cost_usd: Decimal,
}

impl ReceiptTotals {
    fn add(&mut self, row: &StatsUsageBreakdownRow, cost: Option<Decimal>) {
        self.requests += row.request_count;
        self.failed += row.failed_requests;
        if !row.usage_observed {
            self.missing_usage += row.request_count;
            return;
        }
        self.input += row.input_tokens;
        self.output += row.output_tokens;
        self.cache_read += row.cache_read_input_tokens;
        self.cache_write += row.cache_creation_input_tokens;
        if let Some(cost) = cost {
            self.cost_usd += cost;
        } else {
            self.unpriced += row.request_count;
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct ReceiptProvider {
    id: Option<i64>,
    name: Option<String>,
    totals: ReceiptTotals,
    models: Vec<ReceiptModel>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct ReceiptModel {
    model: Option<String>,
    totals: ReceiptTotals,
}

fn receipt_lines(
    rows: Vec<StatsUsageBreakdownRow>,
    prices: &HashMap<i64, PriceVersion>,
    provider_multipliers: &HashMap<i64, Decimal>,
) -> (ReceiptTotals, Vec<ReceiptProvider>) {
    let mut totals = ReceiptTotals::default();
    let mut providers = BTreeMap::new();
    let mut models = BTreeMap::<_, ReceiptTotals>::new();
    for row in rows {
        let multiplier = row
            .provider_id
            .and_then(|pid| provider_multipliers.get(&pid).copied());
        let cost = row.price_version_id.and_then(|id| {
            let usage = Usage {
                input_tokens: row.input_tokens,
                output_tokens: row.output_tokens,
                cache_read_input_tokens: row.cache_read_input_tokens,
                cache_creation_input_tokens: row.cache_creation_input_tokens,
                ..Usage::default()
            };
            let cost = prices
                .get(&id)?
                .card
                .cost_for_usage(&usage, row.price_tier_index?)?
                .scaled(multiplier);
            Some(cost.input_usd + cost.output_usd)
        });
        totals.add(&row, cost);
        let provider = providers
            .entry(row.provider_id)
            .or_insert_with(|| ReceiptProvider {
                id: row.provider_id,
                name: row.provider_name.clone(),
                ..ReceiptProvider::default()
            });
        provider.totals.add(&row, cost);
        models
            .entry((row.provider_id, row.model.clone()))
            .or_default()
            .add(&row, cost);
    }
    for ((id, model), totals) in models {
        if let Some(provider) = providers.get_mut(&id) {
            provider.models.push(ReceiptModel { model, totals });
        }
    }
    (totals, providers.into_values().collect())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Receipt {
    pub from: String,
    pub to: String,
    pub timezone: String,
    pub issued_at_ms: i64,
    outside_retention: bool,
    totals: ReceiptTotals,
    providers: Vec<ReceiptProvider>,
}

impl Receipt {
    pub async fn build(
        state: &SharedState,
        from: NaiveDate,
        to: NaiveDate,
        zone: Tz,
        issued_at_ms: i64,
    ) -> Result<Self, DbError> {
        let (start, end_exclusive) = window(from, to, zone, issued_at_ms)
            .ok_or_else(|| DbError::new("invalid receipt date range".to_owned()))?;
        let end = end_exclusive - 1;
        reconcile_unpriced_usage(state, start, end).await?;
        let rows = state
            .db
            .aggregate_stats_usage_breakdown(start, end, true)
            .await?;
        let mut ids: Vec<_> = rows.iter().filter_map(|row| row.price_version_id).collect();
        ids.sort_unstable();
        ids.dedup();
        let prices = state
            .caches
            .query
            .get_or_load_price_versions(&state.db, &ids)
            .await?
            .into_iter()
            .map(|p| (p.id, p))
            .collect();
        let provider_multipliers = state
            .caches
            .upstream
            .get(&state.db, &state.config.master_key)
            .await
            .map_err(DbError::new)?
            .cost_multipliers();
        let (totals, mut providers) = receipt_lines(rows, &prices, &provider_multipliers);
        providers.sort_by_key(|p| std::cmp::Reverse(p.totals.tokens()));
        for provider in &mut providers {
            provider
                .models
                .sort_by_key(|m| std::cmp::Reverse(m.totals.tokens()));
        }
        let days = i64::from(state.runtime_settings.snapshot().request_log_retention_days);
        Ok(Self {
            from: from.to_string(),
            to: to.to_string(),
            timezone: zone.name().into(),
            issued_at_ms,
            outside_retention: days > 0
                && start < issued_at_ms.saturating_sub(days.saturating_mul(86_400_000)),
            totals,
            providers,
        })
    }
}

impl ReceiptTotals {
    fn tokens(&self) -> i64 {
        self.input + self.output + self.cache_read + self.cache_write
    }
}

pub fn window(from: NaiveDate, to: NaiveDate, zone: Tz, now: i64) -> Option<(i64, i64)> {
    let start = midnight(from, zone)?.timestamp_millis();
    let end = midnight(to.succ_opt()?, zone)?.timestamp_millis();
    let today = chrono::DateTime::from_timestamp_millis(now)?
        .with_timezone(&zone)
        .date_naive();
    (from <= to && to <= today).then_some((start, end.min(now.saturating_add(1))))
}

fn midnight(date: NaiveDate, zone: Tz) -> Option<chrono::DateTime<Tz>> {
    // Some IANA zones advance the clock at midnight. Use the first representable minute.
    let midnight = date.and_hms_opt(0, 0, 0)?;
    (0..1440).find_map(|minute| {
        (midnight + chrono::Duration::minutes(minute))
            .and_local_timezone(zone)
            .earliest()
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::pricing::{ContextPriceTier, PriceCard, PriceRates};

    #[test]
    fn daylight_saving_windows_follow_local_calendar_days() {
        let day = NaiveDate::from_ymd_opt(2026, 3, 8).unwrap();
        let (start, end) =
            window(day, day, chrono_tz::America::New_York, 1_800_000_000_000).unwrap();
        assert_eq!(end - start, 23 * 3_600_000);
        assert!(window(day, day, chrono_tz::Asia::Shanghai, 0).is_none());
    }

    #[test]
    fn receipt_sums_saved_tiers_by_provider_and_separates_unknowns() {
        let rates = PriceRates {
            input: Some(1.into()),
            cache_read: Some(0.into()),
            ..Default::default()
        };
        let price = PriceVersion {
            id: 1,
            card: PriceCard {
                base: rates,
                tiers: vec![ContextPriceTier {
                    over_total_input_tokens: 100_000,
                    rates: PriceRates {
                        input: Some(3.into()),
                        ..rates
                    },
                }],
            },
        };
        let base = StatsUsageBreakdownRow {
            provider_id: Some(1),
            model: Some("shared".into()),
            price_version_id: Some(1),
            price_tier_index: Some(0),
            request_count: 20,
            input_tokens: 1_000_000,
            cache_read_input_tokens: 1_000_000,
            usage_observed: true,
            ..Default::default()
        };
        let rows = vec![
            base.clone(),
            StatsUsageBreakdownRow {
                provider_id: Some(2),
                price_tier_index: Some(1),
                request_count: 1,
                ..base.clone()
            },
            StatsUsageBreakdownRow {
                request_count: 1,
                output_tokens: 1,
                ..base.clone()
            },
            StatsUsageBreakdownRow {
                request_count: 1,
                failed_requests: 1,
                usage_observed: false,
                ..base
            },
        ];
        let (total, providers) = receipt_lines(rows, &HashMap::from([(1, price)]), &HashMap::new());
        assert_eq!(
            (
                total.requests,
                total.failed,
                total.unpriced,
                total.missing_usage
            ),
            (23, 1, 1, 1)
        );
        assert_eq!(
            (total.input, total.output, total.cache_read),
            (3_000_000, 1, 3_000_000)
        );
        assert_eq!(total.cost_usd, Decimal::from(4));
        assert_eq!(providers.len(), 2);
        for (provider, cost) in providers.iter().zip([1, 3]) {
            assert_eq!(provider.models.len(), 1);
            assert_eq!(provider.models[0].totals.cost_usd, Decimal::from(cost));
            assert_eq!(provider.totals.cost_usd, Decimal::from(cost));
        }
    }
}
