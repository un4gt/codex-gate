use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::db::{self, Database, DbError};
use crate::pricing::{PriceCard, PriceVersion};
use crate::types::{
    PricingUsageGroupRow, StatsApiKeyBreakdownRow, StatsOverviewAggRow, StatsOverviewCubeRow,
    StatsSeriesCostGroupRow, StatsUsageBreakdownRow,
};

const MAX_PRICE_VERSION_CACHE_ENTRIES: usize = 256;
const MAX_OVERVIEW_CUBE_CACHE_ENTRIES: usize = 4;
const OVERVIEW_CUBE_TTL: Duration = Duration::from_secs(3);
const PROVIDER_USAGE_TOTALS_TTL: Duration = Duration::from_secs(5);
const OVERVIEW_WINDOW_QUANTUM_MS: i64 = 2_000;

type SeriesCostKey = (i64, Option<i64>, Option<i64>, Option<i32>);
type PricingGroupKey = (Option<i64>, Option<i32>, i32);
type UsageBreakdownKey = (
    bool,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<i32>,
    i32,
);
type ApiKeyBreakdownKey = (i64, Option<i64>, bool, Option<i64>, Option<i32>);
type IncompletePriceStamp = (u64, i64, i64);
type IncompletePriceCacheValue = (IncompletePriceStamp, Arc<[i64]>);
type ProviderTotalsCacheValue = (u64, Instant, Arc<HashMap<i64, Value>>);
type OverviewCubeCacheEntry = (OverviewCacheKey, Instant, Arc<Vec<StatsOverviewCubeRow>>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OverviewCacheKey {
    generation: u64,
    from_key: i64,
    to_key: i64,
    interval_ms: i64,
    quantized: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FoldedStatsOverview {
    pub buckets: Vec<(i64, StatsOverviewAggRow)>,
    pub series_cost_groups: Vec<StatsSeriesCostGroupRow>,
    pub pricing_groups: Vec<PricingUsageGroupRow>,
    pub usage_breakdown_all: Vec<StatsUsageBreakdownRow>,
    pub api_key_breakdown_rows: Vec<StatsApiKeyBreakdownRow>,
}

/// Folds a single-pass `StatsOverviewCubeRow` slice into the exact five summary
/// projections required by `/api/v1/stats/overview`, guaranteeing snapshot
/// consistency across KPIs, trend buckets, cost series, and model/provider/key tables.
pub fn fold_stats_overview_cube(cube: &[StatsOverviewCubeRow]) -> FoldedStatsOverview {
    let mut buckets_map: BTreeMap<i64, StatsOverviewAggRow> = BTreeMap::new();
    let mut series_cost_map: BTreeMap<SeriesCostKey, StatsSeriesCostGroupRow> = BTreeMap::new();
    let mut pricing_groups_map: BTreeMap<PricingGroupKey, PricingUsageGroupRow> = BTreeMap::new();
    let mut usage_breakdown_map: HashMap<UsageBreakdownKey, StatsUsageBreakdownRow> =
        HashMap::new();
    let mut api_key_map: BTreeMap<ApiKeyBreakdownKey, StatsApiKeyBreakdownRow> = BTreeMap::new();

    for row in cube {
        buckets_map
            .entry(row.bucket_start_ms)
            .or_default()
            .accumulate(&row.agg);

        let norm_vid = row.raw_price_version_id.filter(|&id| id != 0);
        let norm_tier = row.raw_price_tier_index.filter(|&idx| idx >= 0);

        if row.usage_observed {
            let sc = series_cost_map
                .entry((row.bucket_start_ms, row.provider_id, norm_vid, norm_tier))
                .or_insert_with(|| StatsSeriesCostGroupRow {
                    bucket_start_ms: row.bucket_start_ms,
                    provider_id: row.provider_id,
                    price_version_id: norm_vid,
                    price_tier_index: norm_tier,
                    request_count: 0,
                    input_tokens: 0,
                    output_tokens: 0,
                    cache_read_input_tokens: 0,
                    cache_creation_input_tokens: 0,
                });
            sc.request_count += row.request_count;
            sc.input_tokens += row.agg.input_tokens;
            sc.output_tokens += row.agg.output_tokens;
            sc.cache_read_input_tokens += row.agg.cache_read_input_tokens;
            sc.cache_creation_input_tokens += row.agg.cache_creation_input_tokens;

            let pg = pricing_groups_map
                .entry((
                    row.raw_price_version_id,
                    row.raw_price_tier_index,
                    row.token_mask,
                ))
                .or_insert_with(|| PricingUsageGroupRow {
                    price_version_id: row.raw_price_version_id,
                    price_tier_index: row.raw_price_tier_index,
                    request_count: 0,
                    input_tokens: 0,
                    output_tokens: 0,
                    cache_read_input_tokens: 0,
                    cache_creation_input_tokens: 0,
                });
            pg.request_count += row.request_count;
            pg.input_tokens += row.agg.input_tokens;
            pg.output_tokens += row.agg.output_tokens;
            pg.cache_read_input_tokens += row.agg.cache_read_input_tokens;
            pg.cache_creation_input_tokens += row.agg.cache_creation_input_tokens;
        }

        let ub = usage_breakdown_map
            .entry((
                row.usage_observed,
                row.model.clone(),
                row.provider_id,
                norm_vid,
                norm_tier,
                row.token_mask,
            ))
            .or_insert_with(|| StatsUsageBreakdownRow {
                usage_observed: row.usage_observed,
                failed_requests: 0,
                duration_ms_sum: 0,
                model: row.model.clone(),
                provider_id: row.provider_id,
                provider_name: row.provider_name.clone(),
                price_version_id: norm_vid,
                price_tier_index: norm_tier,
                request_count: 0,
                input_tokens: 0,
                output_tokens: 0,
                cache_read_input_tokens: 0,
                cache_creation_input_tokens: 0,
            });
        if ub.provider_name.is_none() && row.provider_name.is_some() {
            ub.provider_name = row.provider_name.clone();
        }
        ub.failed_requests += row.agg.request_failed;
        ub.duration_ms_sum += row.agg.wait_time_ms;
        ub.request_count += row.request_count;
        ub.input_tokens += row.agg.input_tokens;
        ub.output_tokens += row.agg.output_tokens;
        ub.cache_read_input_tokens += row.agg.cache_read_input_tokens;
        ub.cache_creation_input_tokens += row.agg.cache_creation_input_tokens;

        let ak = api_key_map
            .entry((
                row.api_key_id,
                row.provider_id,
                row.usage_observed,
                norm_vid,
                norm_tier,
            ))
            .or_insert_with(|| StatsApiKeyBreakdownRow {
                api_key_id: row.api_key_id,
                api_key_name: row.api_key_name.clone(),
                provider_id: row.provider_id,
                usage_observed: row.usage_observed,
                price_version_id: norm_vid,
                price_tier_index: norm_tier,
                request_count: 0,
                failed_requests: 0,
                duration_ms_sum: 0,
                input_tokens: 0,
                output_tokens: 0,
                cache_read_input_tokens: 0,
                cache_creation_input_tokens: 0,
            });
        if ak.api_key_name.is_none() && row.api_key_name.is_some() {
            ak.api_key_name = row.api_key_name.clone();
        }
        ak.request_count += row.request_count;
        ak.failed_requests += row.agg.request_failed;
        ak.duration_ms_sum += row.agg.wait_time_ms;
        ak.input_tokens += row.agg.input_tokens;
        ak.output_tokens += row.agg.output_tokens;
        ak.cache_read_input_tokens += row.agg.cache_read_input_tokens;
        ak.cache_creation_input_tokens += row.agg.cache_creation_input_tokens;
    }

    let mut usage_breakdown_all: Vec<StatsUsageBreakdownRow> =
        usage_breakdown_map.into_values().collect();
    usage_breakdown_all.sort_by(|a, b| {
        let a_tokens = a.input_tokens
            + a.output_tokens
            + a.cache_read_input_tokens
            + a.cache_creation_input_tokens;
        let b_tokens = b.input_tokens
            + b.output_tokens
            + b.cache_read_input_tokens
            + b.cache_creation_input_tokens;
        b_tokens
            .cmp(&a_tokens)
            .then_with(|| a.model.cmp(&b.model))
            .then_with(|| a.provider_id.cmp(&b.provider_id))
            .then_with(|| a.usage_observed.cmp(&b.usage_observed))
            .then_with(|| a.price_version_id.cmp(&b.price_version_id))
            .then_with(|| a.price_tier_index.cmp(&b.price_tier_index))
    });

    FoldedStatsOverview {
        buckets: buckets_map.into_iter().collect(),
        series_cost_groups: series_cost_map.into_values().collect(),
        pricing_groups: pricing_groups_map.into_values().collect(),
        usage_breakdown_all,
        api_key_breakdown_rows: api_key_map.into_values().collect(),
    }
}

/// Strictly bounded (`< 32 KiB` RAM) query cache for immutable price cards and
/// generation-invalidated admin aggregations.
#[derive(Default)]
pub struct QueryCache {
    price_versions: RwLock<HashMap<i64, PriceCard>>,
    incomplete_price_versions: RwLock<Option<IncompletePriceCacheValue>>,
    provider_usage_totals: RwLock<Option<ProviderTotalsCacheValue>>,
    overview_cubes: RwLock<Vec<OverviewCubeCacheEntry>>,
}

impl QueryCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads immutable `PriceVersion` records by ID, serving cached `PriceCard`s
    /// from memory without dynamic `IN (...)` queries or JSON reparsing.
    pub async fn get_or_load_price_versions(
        &self,
        db: &Database,
        ids: &[i64],
    ) -> Result<Vec<PriceVersion>, DbError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut unique_ids = ids.to_vec();
        unique_ids.sort_unstable();
        unique_ids.dedup();

        let mut found = Vec::with_capacity(unique_ids.len());
        let mut missing = Vec::new();
        {
            let guard = self
                .price_versions
                .read()
                .unwrap_or_else(|e| e.into_inner());
            for &id in &unique_ids {
                if let Some(card) = guard.get(&id) {
                    found.push(PriceVersion {
                        id,
                        card: card.clone(),
                    });
                } else {
                    missing.push(id);
                }
            }
        }

        if missing.is_empty() {
            return Ok(found);
        }

        let loaded = db.list_price_versions(&missing).await?;
        if !loaded.is_empty() {
            let mut guard = self
                .price_versions
                .write()
                .unwrap_or_else(|e| e.into_inner());
            if guard.len().saturating_add(loaded.len()) > MAX_PRICE_VERSION_CACHE_ENTRIES {
                guard.clear();
                guard.shrink_to(MAX_PRICE_VERSION_CACHE_ENTRIES);
            }
            for version in &loaded {
                guard.insert(version.id, version.card.clone());
            }
            found.extend(loaded);
            found.sort_unstable_by_key(|v| v.id);
        }
        Ok(found)
    }

    /// Returns IDs of `model_prices` rows whose `PriceCard` lacks a complete
    /// 4-rate definition, cached against `(stats_generation, count, max_id)`.
    pub async fn get_or_load_incomplete_price_version_ids(
        &self,
        db: &Database,
    ) -> Result<Arc<[i64]>, DbError> {
        let (count, max_id) = db.model_prices_table_stamp().await?;
        let stamp = (db::stats_generation(), count, max_id);
        {
            let guard = self
                .incomplete_price_versions
                .read()
                .unwrap_or_else(|e| e.into_inner());
            if let Some((cached_stamp, ids)) = guard.as_ref()
                && *cached_stamp == stamp
            {
                return Ok(Arc::clone(ids));
            }
        }

        let ids: Arc<[i64]> = Arc::from(db.list_incomplete_price_version_ids().await?);
        {
            let mut guard = self
                .incomplete_price_versions
                .write()
                .unwrap_or_else(|e| e.into_inner());
            *guard = Some((stamp, Arc::clone(&ids)));
        }
        Ok(ids)
    }

    /// Caches lifetime provider usage totals from `stats_hourly` for up to 5s,
    /// invalidated immediately whenever `stats_generation()` advances.
    pub async fn get_or_load_provider_usage_totals(
        &self,
        db: &Database,
    ) -> Result<Arc<HashMap<i64, Value>>, DbError> {
        let generation = db::stats_generation();
        let now = Instant::now();
        {
            let guard = self
                .provider_usage_totals
                .read()
                .unwrap_or_else(|e| e.into_inner());
            if let Some((cached_gen, cached_at, payload)) = guard.as_ref()
                && *cached_gen == generation
                && now.saturating_duration_since(*cached_at) < PROVIDER_USAGE_TOTALS_TTL
            {
                return Ok(Arc::clone(payload));
            }
        }

        let rows = db.aggregate_stats_provider_usage_totals().await?;
        let map: HashMap<i64, Value> = rows
            .into_iter()
            .map(|row| {
                (
                    row.provider_id,
                    serde_json::json!({
                        "request_count": row.request_count,
                        "input_tokens": row.input_tokens,
                        "output_tokens": row.output_tokens,
                        "cache_read_input_tokens": row.cache_read_input_tokens,
                        "cache_creation_input_tokens": row.cache_creation_input_tokens,
                        "total_tokens": row.total_tokens,
                    }),
                )
            })
            .collect();
        let arc = Arc::new(map);
        {
            let mut guard = self
                .provider_usage_totals
                .write()
                .unwrap_or_else(|e| e.into_inner());
            *guard = Some((db::stats_generation(), Instant::now(), Arc::clone(&arc)));
        }
        Ok(arc)
    }

    /// Caches unified overview cubes (up to 4 periods for 3s), invalidated
    /// immediately on any stats/log/price/provider/key write.
    pub async fn get_or_load_overview_cube(
        &self,
        db: &Database,
        from_ms: i64,
        to_ms: i64,
        interval_ms: i64,
        quantize_window: bool,
    ) -> Result<Arc<Vec<StatsOverviewCubeRow>>, DbError> {
        let generation = db::stats_generation();
        let key = OverviewCacheKey {
            generation,
            from_key: if quantize_window {
                from_ms.div_euclid(OVERVIEW_WINDOW_QUANTUM_MS)
            } else {
                from_ms
            },
            to_key: if quantize_window {
                to_ms.div_euclid(OVERVIEW_WINDOW_QUANTUM_MS)
            } else {
                to_ms
            },
            interval_ms,
            quantized: quantize_window,
        };
        let now = Instant::now();
        {
            let guard = self
                .overview_cubes
                .read()
                .unwrap_or_else(|e| e.into_inner());
            if let Some((_, cached_at, rows)) = guard.iter().find(|(k, _, _)| *k == key)
                && now.saturating_duration_since(*cached_at) < OVERVIEW_CUBE_TTL
            {
                return Ok(Arc::clone(rows));
            }
        }

        let post_generation = db::stats_generation();
        let rows = Arc::new(
            db.aggregate_stats_overview_cube(from_ms, to_ms, interval_ms)
                .await?,
        );
        if post_generation == db::stats_generation() {
            let store_key = OverviewCacheKey {
                generation: post_generation,
                ..key
            };
            let stored_at = Instant::now();
            let mut guard = self
                .overview_cubes
                .write()
                .unwrap_or_else(|e| e.into_inner());
            guard.retain(|(k, cached_at, _)| {
                *k != store_key
                    && k.generation == post_generation
                    && stored_at.saturating_duration_since(*cached_at) < OVERVIEW_CUBE_TTL
            });
            if guard.len() >= MAX_OVERVIEW_CUBE_CACHE_ENTRIES {
                guard.remove(0);
            }
            guard.push((store_key, stored_at, Arc::clone(&rows)));
        }
        Ok(rows)
    }
}
