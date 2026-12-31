use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use parking_lot::RwLock;
use tokio::sync::Mutex as AsyncMutex;

use crate::cache::policy::UpstreamCachePolicy;
use crate::codex_oauth::CodexOAuthRoutingAccount;
use crate::db::Database;
use crate::pricing::{PriceCard, PriceVersion};
use crate::types::{
    ModelAlias, ModelAliasTarget, ModelRoute, ProviderGroupMembership, UpstreamEndpoint,
    UpstreamKey, UpstreamProvider,
};

/// Compact, sorted lookup table for global model prices.
/// Interns identical `PriceCard` structures so thousands of synced catalog entries
/// occupy ~250 KiB instead of a multi-megabyte power-of-two `HashMap`.
#[derive(Clone, Debug, Default)]
pub struct GlobalPriceTable {
    cards: Box<[PriceCard]>,
    entries: Box<[(Box<str>, i64, u32)]>,
}

impl GlobalPriceTable {
    pub fn from_prices(prices: impl IntoIterator<Item = (String, PriceVersion)>) -> Self {
        let mut raw: Vec<(String, PriceVersion)> = prices.into_iter().collect();
        raw.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let mut cards: Vec<PriceCard> = Vec::new();
        let mut entries: Vec<(Box<str>, i64, u32)> = Vec::with_capacity(raw.len());
        for (name, version) in raw {
            let card_idx = match cards.iter().position(|existing| existing == &version.card) {
                Some(idx) => idx as u32,
                None => {
                    let idx = cards.len() as u32;
                    cards.push(version.card);
                    idx
                }
            };
            entries.push((name.into_boxed_str(), version.id, card_idx));
        }
        Self {
            cards: cards.into_boxed_slice(),
            entries: entries.into_boxed_slice(),
        }
    }

    pub fn get(&self, model_name: &str) -> Option<PriceVersion> {
        let idx = self
            .entries
            .binary_search_by(|(name, _, _)| (**name).cmp(model_name))
            .ok()?;
        let (_, id, card_idx) = &self.entries[idx];
        Some(PriceVersion {
            id: *id,
            card: self.cards[*card_idx as usize].clone(),
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct UpstreamSnapshot {
    pub providers: Vec<UpstreamProvider>,
    pub route_policies: HashMap<String, crate::db::upstream_config::RoutePolicy>,
    pub keys_by_provider: HashMap<i64, Vec<UpstreamKey>>,
    pub endpoints_by_provider: HashMap<i64, Vec<UpstreamEndpoint>>,
    pub groups_by_provider: HashMap<i64, Vec<ProviderGroupMembership>>,
    pub routes_by_model: HashMap<String, ModelRoute>,
    pub provider_models_by_provider: HashMap<i64, HashMap<String, ProviderModelState>>,
    pub alias_to_provider_model: HashMap<String, ProviderModelAliasTarget>,
    pub model_aliases_by_name: HashMap<String, ModelAlias>,
    pub alias_targets_by_alias: HashMap<i64, Vec<ModelAliasTarget>>,
    pub key_models_by_key: HashMap<i64, HashMap<String, bool>>,
    pub globally_disabled_models: HashSet<String>,
    pub codex_oauth_by_key: HashMap<i64, CodexOAuthRoutingAccount>,
    pub model_registry_ids: Vec<String>,
    pub provider_prices_by_model: Arc<HashMap<i64, HashMap<String, PriceVersion>>>,
    pub global_prices: Arc<GlobalPriceTable>,
}

impl UpstreamSnapshot {
    pub fn cost_multipliers(&self) -> HashMap<i64, rust_decimal::Decimal> {
        self.providers
            .iter()
            .filter_map(|provider| provider.cost_multiplier.map(|rate| (provider.id, rate)))
            .collect()
    }

    pub fn find_global_price(&self, model_name: &str) -> Option<PriceVersion> {
        self.global_prices.get(model_name)
    }

    pub fn find_price(&self, provider_id: i64, model_name: &str) -> Option<PriceVersion> {
        self.provider_prices_by_model
            .get(&provider_id)
            .and_then(|items| items.get(model_name))
            .cloned()
            .or_else(|| self.global_prices.get(model_name))
    }

    pub fn find_price_for_request(
        &self,
        provider_id: i64,
        requested_model: &str,
        upstream_model: &str,
    ) -> Option<PriceVersion> {
        self.find_price(provider_id, upstream_model).or_else(|| {
            if requested_model == upstream_model {
                None
            } else {
                self.find_price(provider_id, requested_model)
            }
        })
    }

    pub fn find_price_for_historical_request(
        &self,
        provider_id: i64,
        requested_model: &str,
    ) -> Option<PriceVersion> {
        let requested_price = self.find_price(provider_id, requested_model);
        let mut upstream_models = BTreeSet::new();

        if let Some(target) = self.alias_to_provider_model.get(requested_model)
            && target.provider_id == provider_id
            && target.enabled
        {
            upstream_models.insert(target.upstream_model.clone());
        }

        if let Some(policy) = crate::db::upstream_config::resolve_matching_policy(
            &self.route_policies,
            requested_model,
        ) && policy.model_name != "*"
            && policy.enabled
        {
            for target in policy
                .targets
                .iter()
                .filter(|target| target.provider_id == provider_id && target.enabled)
            {
                upstream_models
                    .insert(target.effective_upstream_model(requested_model).to_string());
            }
        } else if let Some(alias) = self.model_aliases_by_name.get(requested_model)
            && alias.enabled
        {
            for target in self
                .alias_targets_by_alias
                .get(&alias.id)
                .into_iter()
                .flatten()
                .filter(|target| target.provider_id == provider_id && target.enabled)
            {
                upstream_models.insert(target.upstream_model.clone());
            }
        }

        if upstream_models.is_empty() {
            upstream_models.insert(requested_model.to_string());
        }

        let mut common_price: Option<Option<PriceVersion>> = None;
        for upstream_model in upstream_models {
            let effective = self
                .find_price(provider_id, &upstream_model)
                .or_else(|| requested_price.clone());
            if let Some(existing) = &common_price {
                if existing.as_ref().map(|price| price.id)
                    != effective.as_ref().map(|price| price.id)
                {
                    return None;
                }
            } else {
                common_price = Some(effective);
            }
        }

        common_price.flatten().or(requested_price)
    }

    pub fn is_model_globally_enabled(&self, model_name: &str) -> bool {
        !self.globally_disabled_models.contains(model_name)
    }

    pub fn provider_model_state(
        &self,
        provider_id: i64,
        upstream_model: &str,
    ) -> Option<ProviderModelState> {
        self.provider_models_by_provider
            .get(&provider_id)
            .and_then(|models| models.get(upstream_model))
            .copied()
    }

    pub fn key_allows_model(&self, key_id: i64, upstream_model: &str) -> bool {
        match self.key_models_by_key.get(&key_id) {
            Some(models) if !models.is_empty() => {
                models.get(upstream_model).copied().unwrap_or(false)
            }
            Some(_) => true,
            None => true,
        }
    }

    fn rebuild_model_registry_ids(&mut self) {
        let mut ids = BTreeSet::new();
        let mut active_targets: HashMap<i64, HashSet<String>> = HashMap::new();

        for provider in self.providers.iter().filter(|provider| provider.enabled) {
            let Some(models) = self.provider_models_by_provider.get(&provider.id) else {
                continue;
            };
            let Some(keys) = self.keys_by_provider.get(&provider.id) else {
                continue;
            };
            for (upstream_model, state) in models {
                if !state.is_active() || !self.is_model_globally_enabled(upstream_model) {
                    continue;
                }
                if !keys.iter().any(|key| {
                    key.enabled
                        && self.key_allows_model(key.id, upstream_model)
                        && (provider.provider_type != crate::codex_oauth::PROVIDER_TYPE
                            || self.codex_oauth_by_key.get(&key.id).is_some_and(|account| {
                                account.is_routable(
                                    crate::util::now_ms(),
                                    crate::codex_oauth::DEFAULT_QUOTA_BLOCK_CAP_MS,
                                )
                            }))
                }) {
                    continue;
                }
                ids.insert(upstream_model.clone());
                active_targets
                    .entry(provider.id)
                    .or_default()
                    .insert(upstream_model.clone());
            }
        }

        for policy in self.route_policies.values() {
            if policy.model_name == "*"
                || policy.is_pattern()
                || !policy.enabled
                || !self.is_model_globally_enabled(&policy.model_name)
            {
                continue;
            }
            if policy.targets.iter().any(|target| {
                if !target.enabled {
                    return false;
                }
                let upstream_model = target.effective_upstream_model(&policy.model_name);
                self.is_model_globally_enabled(upstream_model)
                    && active_targets
                        .get(&target.provider_id)
                        .is_some_and(|models| models.contains(upstream_model))
            }) {
                ids.insert(policy.model_name.clone());
            }
        }

        for alias in self.model_aliases_by_name.values() {
            if self.route_policies.contains_key(&alias.name)
                || !alias.enabled
                || !self.is_model_globally_enabled(&alias.name)
            {
                continue;
            }
            let Some(targets) = self.alias_targets_by_alias.get(&alias.id) else {
                continue;
            };
            if targets.iter().any(|target| {
                target.enabled
                    && self.is_model_globally_enabled(&target.upstream_model)
                    && active_targets
                        .get(&target.provider_id)
                        .is_some_and(|models| models.contains(&target.upstream_model))
            }) {
                ids.insert(alias.name.clone());
            }
        }

        for (alias, target) in &self.alias_to_provider_model {
            if target.enabled
                && self.is_model_globally_enabled(alias)
                && self.is_model_globally_enabled(&target.upstream_model)
                && active_targets
                    .get(&target.provider_id)
                    .is_some_and(|models| models.contains(&target.upstream_model))
            {
                ids.insert(alias.clone());
            }
        }

        self.model_registry_ids = ids.into_iter().collect();
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProviderModelState {
    pub enabled: bool,
    pub available: bool,
    pub responses_via_chat_enabled: bool,
    pub messages_via_chat_enabled: bool,
    pub messages_via_responses_enabled: bool,
}

impl ProviderModelState {
    pub fn is_active(&self) -> bool {
        self.enabled && self.available
    }
}

#[derive(Clone, Debug)]
pub struct ProviderModelAliasTarget {
    pub provider_id: i64,
    pub upstream_model: String,
    pub enabled: bool,
}

#[derive(Clone)]
struct UpstreamCached {
    value: Arc<UpstreamSnapshot>,
    loaded_at: Instant,
}

#[derive(Clone)]
struct CachedPriceTables {
    fingerprint: (i64, i64, i64),
    provider_prices_by_model: Arc<HashMap<i64, HashMap<String, PriceVersion>>>,
    global_prices: Arc<GlobalPriceTable>,
}

pub struct UpstreamCache {
    policy: UpstreamCachePolicy,
    state: RwLock<Option<UpstreamCached>>,
    prices_cache: RwLock<Option<CachedPriceTables>>,
    refresh_lock: AsyncMutex<()>,
}

impl UpstreamCache {
    pub fn new(policy: UpstreamCachePolicy) -> Self {
        Self {
            policy,
            state: RwLock::new(None),
            prices_cache: RwLock::new(None),
            refresh_lock: AsyncMutex::new(()),
        }
    }

    pub async fn get(
        &self,
        db: &Database,
        master_key: &str,
    ) -> Result<Arc<UpstreamSnapshot>, String> {
        if let Some(hit) = self.get_fresh() {
            return Ok(hit);
        }

        let stale = self.get_stale_within_grace();
        let _refresh_guard = self.refresh_lock.lock().await;

        if let Some(hit) = self.get_fresh() {
            return Ok(hit);
        }

        match self.load_snapshot(db, master_key).await {
            Ok(snapshot) => {
                self.set_snapshot(snapshot.clone());
                Ok(snapshot)
            }
            Err(error) => stale.ok_or(error),
        }
    }

    pub fn invalidate(&self) {
        *self.state.write() = None;
        *self.prices_cache.write() = None;
    }

    fn get_fresh(&self) -> Option<Arc<UpstreamSnapshot>> {
        let guard = self.state.read();
        let hit = guard.as_ref()?;
        if hit.loaded_at.elapsed() > self.policy.ttl {
            return None;
        }
        Some(hit.value.clone())
    }

    fn get_stale_within_grace(&self) -> Option<Arc<UpstreamSnapshot>> {
        let guard = self.state.read();
        let hit = guard.as_ref()?;
        if hit.loaded_at.elapsed() > self.policy.ttl.saturating_add(self.policy.stale_grace) {
            return None;
        }
        Some(hit.value.clone())
    }

    fn set_snapshot(&self, snapshot: Arc<UpstreamSnapshot>) {
        *self.state.write() = Some(UpstreamCached {
            value: snapshot,
            loaded_at: Instant::now(),
        });
    }

    async fn load_snapshot(
        &self,
        db: &Database,
        master_key: &str,
    ) -> Result<Arc<UpstreamSnapshot>, String> {
        let (providers, groups_by_provider) = tokio::try_join!(
            db.list_upstream_providers(),
            db.list_provider_group_memberships(),
        )
        .map_err(|e| e.to_string())?;
        let upstream_keys = db
            .list_upstream_keys(master_key)
            .await
            .map_err(|e| e.to_string())?;
        let codex_accounts = db
            .list_codex_oauth_accounts(master_key)
            .await
            .map_err(|e| e.to_string())?;
        let endpoints = db
            .list_upstream_endpoints()
            .await
            .map_err(|e| e.to_string())?;
        let routes = db.list_model_routes().await.map_err(|e| e.to_string())?;
        let provider_models = db
            .list_all_provider_models()
            .await
            .map_err(|e| e.to_string())?;
        let model_aliases = db.list_model_aliases().await.map_err(|e| e.to_string())?;
        let model_alias_targets = db
            .list_model_alias_targets(None)
            .await
            .map_err(|e| e.to_string())?;
        let gateway_model_policies = db
            .list_gateway_model_policies()
            .await
            .map_err(|e| e.to_string())?;
        let key_models = db
            .list_all_upstream_key_models()
            .await
            .map_err(|e| e.to_string())?;
        let prices_fingerprint = db
            .active_model_prices_fingerprint()
            .await
            .map_err(|e| e.to_string())?;
        let cached_prices = self
            .prices_cache
            .read()
            .as_ref()
            .filter(|entry| entry.fingerprint == prices_fingerprint)
            .cloned();
        let (provider_prices_by_model, global_prices) = if let Some(hit) = cached_prices {
            (hit.provider_prices_by_model, hit.global_prices)
        } else {
            let prices = db
                .list_latest_model_prices()
                .await
                .map_err(|e| e.to_string())?;
            let mut provider_map: HashMap<i64, HashMap<String, PriceVersion>> = HashMap::new();
            let mut global_entries: Vec<(String, PriceVersion)> = Vec::new();
            for price in prices {
                let version = PriceVersion {
                    id: price.id,
                    card: price.price,
                };
                if let Some(provider_id) = price.provider_id {
                    provider_map
                        .entry(provider_id)
                        .or_default()
                        .insert(price.model_name, version);
                } else {
                    global_entries.push((price.model_name, version));
                }
            }
            for items in provider_map.values_mut() {
                items.shrink_to_fit();
            }
            provider_map.shrink_to_fit();
            let provider_arc = Arc::new(provider_map);
            let global_arc = Arc::new(GlobalPriceTable::from_prices(global_entries));
            *self.prices_cache.write() = Some(CachedPriceTables {
                fingerprint: prices_fingerprint,
                provider_prices_by_model: provider_arc.clone(),
                global_prices: global_arc.clone(),
            });
            crate::util::trim_allocator_memory();
            (provider_arc, global_arc)
        };

        let mut keys_by_provider: HashMap<i64, Vec<UpstreamKey>> = HashMap::new();
        for key in upstream_keys {
            keys_by_provider
                .entry(key.provider_id)
                .or_default()
                .push(key);
        }
        let codex_oauth_by_key = codex_accounts
            .into_iter()
            .map(|account| (account.upstream_key_id, account.routing()))
            .collect::<HashMap<_, _>>();
        let mut endpoints_by_provider: HashMap<i64, Vec<UpstreamEndpoint>> = HashMap::new();
        for endpoint in endpoints {
            endpoints_by_provider
                .entry(endpoint.provider_id)
                .or_default()
                .push(endpoint);
        }

        let mut routes_by_model = HashMap::new();
        for route in routes {
            routes_by_model.insert(route.model_name.clone(), route);
        }

        let mut provider_models_by_provider: HashMap<i64, HashMap<String, ProviderModelState>> =
            HashMap::new();
        let mut alias_to_provider_model: HashMap<String, ProviderModelAliasTarget> = HashMap::new();
        for model in provider_models {
            provider_models_by_provider
                .entry(model.provider_id)
                .or_default()
                .insert(
                    model.upstream_model.clone(),
                    ProviderModelState {
                        enabled: model.enabled,
                        available: model.available,
                        responses_via_chat_enabled: model.responses_via_chat_enabled,
                        messages_via_chat_enabled: model.messages_via_chat_enabled,
                        messages_via_responses_enabled: model.messages_via_responses_enabled,
                    },
                );

            if let Some(alias) = model
                .alias
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                alias_to_provider_model.insert(
                    alias.to_string(),
                    ProviderModelAliasTarget {
                        provider_id: model.provider_id,
                        upstream_model: model.upstream_model.clone(),
                        enabled: model.enabled && model.available,
                    },
                );
            }
        }

        let mut model_aliases_by_name = HashMap::new();
        for alias in model_aliases {
            model_aliases_by_name.insert(alias.name.clone(), alias);
        }

        let mut alias_targets_by_alias: HashMap<i64, Vec<ModelAliasTarget>> = HashMap::new();
        for target in model_alias_targets {
            alias_targets_by_alias
                .entry(target.alias_id)
                .or_default()
                .push(target);
        }
        for targets in alias_targets_by_alias.values_mut() {
            targets.sort_by(|left, right| {
                left.priority
                    .cmp(&right.priority)
                    .then_with(|| right.weight.cmp(&left.weight))
                    .then_with(|| left.id.cmp(&right.id))
            });
        }

        let mut key_models_by_key: HashMap<i64, HashMap<String, bool>> = HashMap::new();
        for model in key_models {
            key_models_by_key
                .entry(model.upstream_key_id)
                .or_default()
                .insert(model.model_name, model.enabled);
        }

        let globally_disabled_models = gateway_model_policies
            .into_iter()
            .filter(|policy| !policy.enabled)
            .map(|policy| policy.model_name)
            .collect::<HashSet<_>>();

        let mut snapshot = UpstreamSnapshot {
            route_policies: db.route_policies().await.map_err(|e| e.to_string())?,
            providers,
            keys_by_provider,
            endpoints_by_provider,
            groups_by_provider,
            routes_by_model,
            provider_models_by_provider,
            alias_to_provider_model,
            model_aliases_by_name,
            alias_targets_by_alias,
            key_models_by_key,
            globally_disabled_models,
            codex_oauth_by_key,
            model_registry_ids: Vec::new(),
            provider_prices_by_model,
            global_prices,
        };
        let options = db
            .request_options(master_key)
            .await
            .map_err(|e| e.to_string())?;
        for provider in &mut snapshot.providers {
            if let Some(opt) = options.get(&provider.id) {
                provider.request_timeout_ms = opt.timeout_ms;
                provider.endpoint_failover = opt.endpoint_failover;
                provider.proxy_url = opt.proxy_url.clone();
                provider.cost_multiplier = opt.cost_multiplier;
            }
        }
        snapshot.rebuild_model_registry_ids();
        Ok(Arc::new(snapshot))
    }
}

#[cfg(test)]
mod tests {
    use super::{GlobalPriceTable, ProviderModelAliasTarget, ProviderModelState, UpstreamSnapshot};
    use crate::pricing::{PriceCard, PriceRates, PriceVersion};
    use crate::types::{ModelAlias, ModelAliasTarget, UpstreamKey, UpstreamProvider};
    use rust_decimal::Decimal;
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;

    fn price(tag: i64) -> PriceVersion {
        PriceVersion {
            id: tag,
            card: PriceCard {
                base: PriceRates {
                    input: Some(Decimal::new(tag, 0)),
                    ..PriceRates::default()
                },
                tiers: Vec::new(),
            },
        }
    }

    fn snapshot_with_prices() -> UpstreamSnapshot {
        let mut provider_prices_by_model = HashMap::new();
        provider_prices_by_model
            .insert(7, HashMap::from([("upstream-model".to_string(), price(7))]));

        let global_prices =
            GlobalPriceTable::from_prices([("gateway-alias".to_string(), price(3))]);

        UpstreamSnapshot {
            route_policies: HashMap::new(),
            providers: Vec::new(),
            keys_by_provider: HashMap::new(),
            endpoints_by_provider: HashMap::new(),
            groups_by_provider: HashMap::new(),
            routes_by_model: HashMap::new(),
            provider_models_by_provider: HashMap::new(),
            alias_to_provider_model: HashMap::new(),
            model_aliases_by_name: HashMap::new(),
            alias_targets_by_alias: HashMap::new(),
            key_models_by_key: HashMap::new(),
            globally_disabled_models: HashSet::new(),
            codex_oauth_by_key: HashMap::new(),
            model_registry_ids: Vec::new(),
            provider_prices_by_model: Arc::new(provider_prices_by_model),
            global_prices: Arc::new(global_prices),
        }
    }

    fn provider(id: i64, enabled: bool) -> UpstreamProvider {
        UpstreamProvider {
            request_timeout_ms: None,
            endpoint_failover: true,
            proxy_url: None,
            cost_multiplier: None,
            id,
            name: format!("provider-{id}"),
            provider_type: "openai_compatible".to_string(),
            enabled,
            priority: 100,
            weight: 1,
            supports_include_usage: true,
            websocket_enabled: false,
            beta_features: Vec::new(),
            request_overrides: crate::request_overrides::RequestOverrides::default(),
            key_selection_strategy: "weighted".to_string(),
            max_attempts: 2,
            max_concurrency: None,
            circuit_breaker_enabled: true,
            circuit_breaker_failure_threshold: 3,
            circuit_breaker_open_ms: 30_000,
            circuit_breaker_half_open_success_threshold: 2,
        }
    }

    fn key(id: i64, provider_id: i64, enabled: bool) -> UpstreamKey {
        UpstreamKey {
            id,
            provider_id,
            name: format!("key-{id}"),
            secret: "secret".to_string(),
            enabled,
            priority: 100,
            weight: 1,
        }
    }

    fn active_model(responses_via_chat_enabled: bool) -> ProviderModelState {
        ProviderModelState {
            enabled: true,
            available: true,
            responses_via_chat_enabled,
            messages_via_chat_enabled: false,
            messages_via_responses_enabled: false,
        }
    }

    #[test]
    fn find_price_for_request_prefers_upstream_model_price() {
        let snapshot = snapshot_with_prices();

        let found = snapshot
            .find_price_for_request(7, "gateway-alias", "upstream-model")
            .and_then(|item| item.card.base.input);

        assert_eq!(found, Some(Decimal::new(7, 0)));
    }

    #[test]
    fn find_price_for_request_falls_back_to_requested_model_price() {
        let mut snapshot = snapshot_with_prices();
        Arc::make_mut(&mut snapshot.provider_prices_by_model).clear();

        let found = snapshot
            .find_price_for_request(7, "gateway-alias", "upstream-model")
            .and_then(|item| item.card.base.input);

        assert_eq!(found, Some(Decimal::new(3, 0)));
    }

    #[test]
    fn historical_price_should_resolve_unique_provider_model_alias() {
        let mut snapshot = snapshot_with_prices();
        snapshot.alias_to_provider_model.insert(
            "gateway-alias".to_string(),
            ProviderModelAliasTarget {
                provider_id: 7,
                upstream_model: "upstream-model".to_string(),
                enabled: true,
            },
        );

        let found = snapshot
            .find_price_for_historical_request(7, "gateway-alias")
            .and_then(|item| item.card.base.input);

        assert_eq!(found, Some(Decimal::new(7, 0)));
    }

    #[test]
    fn historical_price_should_skip_ambiguous_alias_targets() {
        let mut snapshot = snapshot_with_prices();
        Arc::make_mut(&mut snapshot.provider_prices_by_model).insert(
            7,
            HashMap::from([
                ("upstream-model".to_string(), price(7)),
                ("other-model".to_string(), price(9)),
            ]),
        );
        snapshot.model_aliases_by_name.insert(
            "gateway-alias".to_string(),
            ModelAlias {
                id: 11,
                name: "gateway-alias".to_string(),
                enabled: true,
                mode: "weighted".to_string(),
                created_at_ms: 1,
                updated_at_ms: 1,
            },
        );
        snapshot.alias_targets_by_alias.insert(
            11,
            vec![
                ModelAliasTarget {
                    id: 1,
                    alias_id: 11,
                    provider_id: 7,
                    upstream_model: "upstream-model".to_string(),
                    enabled: true,
                    priority: 100,
                    weight: 1,
                    created_at_ms: 1,
                    updated_at_ms: 1,
                },
                ModelAliasTarget {
                    id: 2,
                    alias_id: 11,
                    provider_id: 7,
                    upstream_model: "other-model".to_string(),
                    enabled: true,
                    priority: 100,
                    weight: 1,
                    created_at_ms: 1,
                    updated_at_ms: 1,
                },
            ],
        );

        assert_eq!(
            snapshot.find_price_for_historical_request(7, "gateway-alias"),
            None
        );
    }

    #[test]
    fn model_registry_should_include_active_models_and_aliases() {
        let mut snapshot = UpstreamSnapshot::default();
        snapshot.providers.push(provider(7, true));
        snapshot.keys_by_provider.insert(7, vec![key(70, 7, true)]);
        snapshot.provider_models_by_provider.insert(
            7,
            HashMap::from([("kimi-k3".to_string(), active_model(true))]),
        );
        snapshot.alias_to_provider_model.insert(
            "kimi-latest".to_string(),
            ProviderModelAliasTarget {
                provider_id: 7,
                upstream_model: "kimi-k3".to_string(),
                enabled: true,
            },
        );
        snapshot.model_aliases_by_name.insert(
            "coding-default".to_string(),
            ModelAlias {
                id: 11,
                name: "coding-default".to_string(),
                enabled: true,
                mode: "priority".to_string(),
                created_at_ms: 1,
                updated_at_ms: 1,
            },
        );
        snapshot.alias_targets_by_alias.insert(
            11,
            vec![ModelAliasTarget {
                id: 12,
                alias_id: 11,
                provider_id: 7,
                upstream_model: "kimi-k3".to_string(),
                enabled: true,
                priority: 10,
                weight: 1,
                created_at_ms: 1,
                updated_at_ms: 1,
            }],
        );

        snapshot.rebuild_model_registry_ids();

        assert_eq!(
            snapshot.model_registry_ids,
            vec![
                "coding-default".to_string(),
                "kimi-k3".to_string(),
                "kimi-latest".to_string(),
            ]
        );
    }

    #[test]
    fn model_registry_should_require_an_enabled_model_capable_key() {
        let mut snapshot = UpstreamSnapshot::default();
        snapshot.providers.push(provider(7, true));
        snapshot.keys_by_provider.insert(7, vec![key(70, 7, true)]);
        snapshot.provider_models_by_provider.insert(
            7,
            HashMap::from([("kimi-k3".to_string(), active_model(true))]),
        );
        snapshot
            .key_models_by_key
            .insert(70, HashMap::from([("other-model".to_string(), true)]));

        snapshot.rebuild_model_registry_ids();

        assert!(snapshot.model_registry_ids.is_empty());
    }

    #[test]
    fn model_registry_should_ignore_routes_protocol_and_runtime_state() {
        let mut snapshot = UpstreamSnapshot::default();
        snapshot.providers.push(provider(7, true));
        snapshot.keys_by_provider.insert(7, vec![key(70, 7, true)]);
        snapshot.provider_models_by_provider.insert(
            7,
            HashMap::from([("kimi-k3".to_string(), active_model(false))]),
        );

        snapshot.rebuild_model_registry_ids();

        assert_eq!(snapshot.model_registry_ids, vec!["kimi-k3".to_string()]);
    }

    #[test]
    fn unified_route_policy_registers_alias_and_resolves_historical_price() {
        use crate::db::upstream_config::{RoutePolicy, RouteTarget};

        let mut snapshot = snapshot_with_prices();
        snapshot.providers.push(provider(7, true));
        snapshot.keys_by_provider.insert(7, vec![key(70, 7, true)]);
        snapshot.provider_models_by_provider.insert(
            7,
            HashMap::from([("upstream-model".to_string(), active_model(true))]),
        );
        snapshot.route_policies.insert(
            "unified-alias".to_string(),
            RoutePolicy {
                model_name: "unified-alias".to_string(),
                enabled: true,
                mode: "ordered".to_string(),
                sticky: true,
                failover: true,
                model_fallback: false,
                targets: vec![RouteTarget {
                    provider_id: 7,
                    upstream_model: Some("upstream-model".to_string()),
                    enabled: true,
                    priority: 10,
                    weight: 1,
                }],
            },
        );

        snapshot.rebuild_model_registry_ids();
        assert_eq!(
            snapshot.model_registry_ids,
            vec!["unified-alias".to_string(), "upstream-model".to_string()]
        );

        let found = snapshot
            .find_price_for_historical_request(7, "unified-alias")
            .and_then(|item| item.card.base.input);
        assert_eq!(found, Some(Decimal::new(7, 0)));
    }
}
