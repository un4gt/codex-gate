use super::{Database, DbError};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::Row;
use std::collections::{HashMap, HashSet};
use std::str::FromStr;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstreamRequestOptions {
    pub timeout_ms: Option<u64>,
    pub endpoint_failover: bool,
    pub proxy_url: Option<String>,
    pub cost_multiplier: Option<Decimal>,
}

impl Default for UpstreamRequestOptions {
    fn default() -> Self {
        Self {
            timeout_ms: None,
            endpoint_failover: true,
            proxy_url: None,
            cost_multiplier: None,
        }
    }
}

macro_rules! with_pool {
    ($db:expr, $pool:ident, $body:block) => {
        match $db {
            Database::Sqlite($pool) => $body,
            Database::Postgres($pool) => $body,
        }
    };
}

fn default_true() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Returns true if `pattern` is a valid non-default wildcard model rule (contains `*`
/// and at least one non-`*` character so it never shadows the `"*"` default route).
pub fn is_valid_wildcard_model_name(pattern: &str) -> bool {
    pattern.contains('*') && pattern.chars().any(|ch| ch != '*')
}

/// Linear-time glob match where `*` matches zero or more arbitrary characters.
pub fn model_pattern_matches(pattern: &str, model: &str) -> bool {
    if !pattern.contains('*') {
        return pattern == model;
    }
    let p = pattern.as_bytes();
    let s = model.as_bytes();
    let (mut pi, mut si) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;

    while si < s.len() {
        if pi < p.len() && p[pi] == s[si] {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star_idx = Some(pi);
            match_idx = si;
            pi += 1;
        } else if let Some(star) = star_idx {
            pi = star + 1;
            match_idx += 1;
            si = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

fn pattern_specificity(
    policy: &RoutePolicy,
) -> (
    usize,
    usize,
    std::cmp::Reverse<usize>,
    std::cmp::Reverse<&str>,
) {
    let literal_chars = policy.model_name.chars().filter(|ch| *ch != '*').count();
    let prefix_len = policy
        .model_name
        .find('*')
        .unwrap_or(policy.model_name.len());
    let wildcards = policy.model_name.chars().filter(|ch| *ch == '*').count();
    (
        literal_chars,
        prefix_len,
        std::cmp::Reverse(wildcards),
        std::cmp::Reverse(policy.model_name.as_str()),
    )
}

/// Resolves the highest-precedence non-default route policy for `requested_model`.
///
/// Precedence:
/// 1. Exact `model_name == requested_model` (even if disabled, so disabled exact rules keep their semantics).
/// 2. Most-specific **enabled** wildcard pattern rule (`*` glob, excluding default route `"*"`),
///    ordered by literal character count desc, literal prefix length desc, wildcard count asc, name asc.
pub fn resolve_matching_policy<'a>(
    policies: &'a HashMap<String, RoutePolicy>,
    requested_model: &str,
) -> Option<&'a RoutePolicy> {
    if requested_model == "*" {
        return policies.get("*");
    }
    if let Some(exact) = policies.get(requested_model) {
        return Some(exact);
    }
    policies
        .values()
        .filter(|policy| {
            policy.enabled
                && policy.is_pattern()
                && model_pattern_matches(&policy.model_name, requested_model)
        })
        .max_by(|a, b| pattern_specificity(a).cmp(&pattern_specificity(b)))
}

pub fn normalize_target_upstream_model(
    requested_model: &str,
    upstream_model: Option<&str>,
) -> Option<String> {
    upstream_model
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != requested_model)
        .map(ToOwned::to_owned)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteTarget {
    pub provider_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_model: Option<String>,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub enabled: bool,
    pub priority: i32,
    pub weight: i32,
}

impl RouteTarget {
    pub fn effective_upstream_model<'a>(&'a self, requested_model: &'a str) -> &'a str {
        self.upstream_model
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(requested_model)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutePolicy {
    pub model_name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub mode: String,
    pub sticky: bool,
    pub failover: bool,
    /// Cross-model automatic fallback (e.g. `gpt-5.4 -> gpt-5.3`). Disabled by default.
    #[serde(default, skip_serializing_if = "is_false")]
    pub model_fallback: bool,
    pub targets: Vec<RouteTarget>,
}

impl RoutePolicy {
    pub fn is_pattern(&self) -> bool {
        self.model_name != "*" && self.model_name.contains('*')
    }

    pub fn has_model_mapping(&self) -> bool {
        self.targets
            .iter()
            .any(|target| target.effective_upstream_model(&self.model_name) != self.model_name)
    }

    /// Primary upstream model for an ordered rule (from the lowest-priority enabled target).
    pub fn primary_upstream_model<'a>(&'a self, requested_model: &'a str) -> Option<&'a str> {
        self.targets
            .iter()
            .enumerate()
            .filter(|(_, target)| target.enabled)
            .min_by_key(|(idx, target)| (target.priority, *idx))
            .map(|(_, target)| target.effective_upstream_model(requested_model))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoutePolicySaveOutcome {
    Saved,
    Conflict,
}

struct LegacyAliasTargetRow {
    provider_id: i64,
    upstream_model: String,
    enabled: bool,
    priority: i32,
    weight: i32,
}

fn dedupe_legacy_alias_targets(
    alias_name: &str,
    rows: &[LegacyAliasTargetRow],
) -> Vec<RouteTarget> {
    let mut targets = Vec::new();
    let mut seen = HashSet::new();
    for pass_enabled in [true, false] {
        for row in rows {
            if row.enabled != pass_enabled || !seen.insert(row.provider_id) {
                continue;
            }
            targets.push(RouteTarget {
                provider_id: row.provider_id,
                upstream_model: normalize_target_upstream_model(
                    alias_name,
                    Some(&row.upstream_model),
                ),
                enabled: row.enabled,
                priority: row.priority.max(0),
                weight: row.weight.max(1),
            });
        }
    }
    targets
}

impl Database {
    /// Versioned, atomic migration. Legacy tables remain as the compatibility snapshot.
    pub async fn migrate_upstream_config(&self) -> Result<(), DbError> {
        with_pool!(self, pool, {
            let mut tx = pool
                .begin_with(if matches!(self, Self::Sqlite(_)) {
                    "BEGIN IMMEDIATE"
                } else {
                    "BEGIN"
                })
                .await?;
            sqlx::raw_sql("CREATE TABLE IF NOT EXISTS upstream_migrations (version INTEGER PRIMARY KEY, report_json TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS api_key_authorization (api_key_id BIGINT PRIMARY KEY REFERENCES api_keys(id) ON DELETE CASCADE, direct BOOLEAN NOT NULL DEFAULT FALSE);
CREATE TABLE IF NOT EXISTS api_key_allowed_providers (api_key_id BIGINT NOT NULL REFERENCES api_keys(id) ON DELETE CASCADE, provider_id BIGINT NOT NULL REFERENCES upstream_providers(id) ON DELETE CASCADE, PRIMARY KEY(api_key_id,provider_id));
CREATE TABLE IF NOT EXISTS model_route_policies (model_name TEXT PRIMARY KEY, data_json TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS upstream_request_options (provider_id BIGINT PRIMARY KEY REFERENCES upstream_providers(id) ON DELETE CASCADE, timeout_ms BIGINT, endpoint_failover BOOLEAN NOT NULL DEFAULT TRUE, proxy_url_enc TEXT, cost_multiplier TEXT);
CREATE TABLE IF NOT EXISTS upstream_sync_state (provider_id BIGINT PRIMARY KEY REFERENCES upstream_providers(id) ON DELETE CASCADE, last_attempt_ms BIGINT, last_success_ms BIGINT, error TEXT);").execute(&mut *tx).await?;
            let exists = sqlx::query("SELECT version FROM upstream_migrations WHERE version=1")
                .fetch_optional(&mut *tx)
                .await?
                .is_some();
            if !exists {
                sqlx::query(
                    "INSERT INTO api_key_authorization (api_key_id) SELECT id FROM api_keys",
                )
                .execute(&mut *tx)
                .await?;
                sqlx::query("INSERT INTO api_key_allowed_providers SELECT DISTINCT k.api_key_id,p.provider_id FROM provider_group_api_keys k JOIN provider_group_providers p ON p.group_id=k.group_id").execute(&mut *tx).await?;
                let rows = sqlx::query(
                    "SELECT id,priority,weight FROM upstream_providers ORDER BY priority,id",
                )
                .fetch_all(&mut *tx)
                .await?;
                let targets = rows
                    .iter()
                    .map(|r| RouteTarget {
                        provider_id: r.get("id"),
                        upstream_model: None,
                        enabled: true,
                        priority: r.get("priority"),
                        weight: r.get("weight"),
                    })
                    .collect::<Vec<_>>();
                let policy = RoutePolicy {
                    model_name: "*".into(),
                    enabled: true,
                    mode: if targets.is_empty() {
                        "ordered"
                    } else {
                        "weighted"
                    }
                    .into(),
                    sticky: true,
                    failover: true,
                    model_fallback: false,
                    targets,
                };
                let data =
                    serde_json::to_string(&policy).map_err(|e| DbError::new(e.to_string()))?;
                sqlx::query("INSERT INTO model_route_policies VALUES ('*',$1)")
                    .bind(data)
                    .execute(&mut *tx)
                    .await?;
                let mut migrated_policies = vec![policy.clone()];
                let routes =
                    sqlx::query("SELECT id,model_name FROM model_routes WHERE enabled=TRUE")
                        .fetch_all(&mut *tx)
                        .await?;
                for route in routes {
                    let ids: Vec<i64> = sqlx::query_scalar(
                        "SELECT provider_id FROM model_route_providers WHERE route_id=$1",
                    )
                    .bind(route.get::<i64, _>("id"))
                    .fetch_all(&mut *tx)
                    .await?;
                    if ids.is_empty() {
                        continue;
                    }
                    let mut migrated = policy.clone();
                    migrated.model_name = route.get("model_name");
                    migrated.targets.retain(|t| ids.contains(&t.provider_id));
                    migrated_policies.push(migrated.clone());
                    let data = serde_json::to_string(&migrated)
                        .map_err(|e| DbError::new(e.to_string()))?;
                    sqlx::query("INSERT INTO model_route_policies VALUES ($1,$2)")
                        .bind(&migrated.model_name)
                        .bind(data)
                        .execute(&mut *tx)
                        .await?;
                }
                let inventory=sqlx::query("SELECT provider_id,upstream_model,enabled,available FROM provider_models").fetch_all(&mut *tx).await?.iter().map(|r|json!({"provider_id":r.get::<i64,_>("provider_id"),"model":r.get::<String,_>("upstream_model"),"enabled":r.get::<bool,_>("enabled"),"available":r.get::<bool,_>("available")})).collect::<Vec<_>>();
                let aliases=sqlx::query("SELECT id,alias_id,provider_id,priority,weight FROM model_alias_targets").fetch_all(&mut *tx).await?.iter().map(|r|json!({"target_id":r.get::<i64,_>("id"),"alias_id":r.get::<i64,_>("alias_id"),"provider_id":r.get::<i64,_>("provider_id"),"priority":r.get::<i32,_>("priority"),"weight":r.get::<i32,_>("weight")})).collect::<Vec<_>>();
                let selector:Option<String>=sqlx::query_scalar("SELECT value_json FROM runtime_settings WHERE key='endpoint_selector_strategy'").fetch_optional(&mut *tx).await?;
                let overrides = sqlx::query("SELECT k.api_key_id,p.provider_id,p.priority_override FROM provider_group_api_keys k JOIN provider_group_providers p ON p.group_id=k.group_id WHERE p.priority_override IS NOT NULL").fetch_all(&mut *tx).await?;
                let affected = overrides.iter().map(|r| json!({"api_key_id":r.get::<i64,_>("api_key_id"),"provider_id":r.get::<i64,_>("provider_id"),"old_priority":r.get::<i32,_>("priority_override")})).collect::<Vec<_>>();
                // Preserve a reviewable per-key priority comparison before removing group overrides.
                let authorizations = sqlx::query("SELECT api_key_id,provider_id FROM api_key_allowed_providers ORDER BY api_key_id,provider_id").fetch_all(&mut *tx).await?;
                let affected_keys = overrides
                    .iter()
                    .map(|r| r.get::<i64, _>("api_key_id"))
                    .collect::<std::collections::BTreeSet<_>>();
                let mut ordering_changes = Vec::new();
                for key_id in affected_keys {
                    let allowed = authorizations
                        .iter()
                        .filter(|r| r.get::<i64, _>("api_key_id") == key_id)
                        .map(|r| r.get::<i64, _>("provider_id"))
                        .collect::<Vec<_>>();
                    for route in &migrated_policies {
                        let mut candidates = route.targets.iter().filter(|t|allowed.contains(&t.provider_id)).map(|t| {
                            let old = overrides.iter().filter(|r| r.get::<i64,_>("api_key_id")==key_id && r.get::<i64,_>("provider_id")==t.provider_id).map(|r|r.get::<i32,_>("priority_override")).min().unwrap_or(t.priority);
                            json!({"provider_id":t.provider_id,"old_priority":old,"new_priority":t.priority,"models":inventory.iter().filter(|m|m["provider_id"]==t.provider_id).map(|m|m["model"].clone()).collect::<Vec<_>>()})
                        }).collect::<Vec<_>>();
                        candidates.sort_by_key(|c| {
                            (c["old_priority"].as_i64(), c["provider_id"].as_i64())
                        });
                        let old_order = candidates
                            .iter()
                            .map(|c| c["provider_id"].clone())
                            .collect::<Vec<_>>();
                        candidates.sort_by_key(|c| {
                            (c["new_priority"].as_i64(), c["provider_id"].as_i64())
                        });
                        let new_order = candidates
                            .iter()
                            .map(|c| c["provider_id"].clone())
                            .collect::<Vec<_>>();
                        ordering_changes.push(json!({"api_key_id":key_id,"model_route":route.model_name,"old_priority_order":old_order,"new_priority_order":new_order,"candidates":candidates}));
                    }
                }
                // Freeze the old multiplicative weight on the target; the router no longer multiplies it.
                sqlx::query("UPDATE model_alias_targets SET weight = CASE WHEN CAST(weight AS BIGINT) * (SELECT weight FROM upstream_providers p WHERE p.id=provider_id) > 2147483647 THEN 2147483647 ELSE CAST(weight AS BIGINT) * (SELECT weight FROM upstream_providers p WHERE p.id=provider_id) END WHERE alias_id IN (SELECT id FROM model_aliases WHERE mode='weighted')").execute(&mut *tx).await?;
                let report = json!({"version":1,"created_at_ms":crate::util::now_ms(),"removed_priority_overrides":affected,"ordering_changes":ordering_changes,"legacy_default_route":policy,"legacy_alias_targets":aliases,"model_inventory_at_migration":inventory,"legacy_endpoint_selector_setting":selector,"endpoint_selection":"healthy endpoints ordered by priority, id; weighted/latency deprecated","retry_limit":"legacy values retained; effective maximum is 3 attempts","rollback":"restore the pre-upgrade database backup"});
                sqlx::query("INSERT INTO upstream_migrations VALUES (1,$1)")
                    .bind(report.to_string())
                    .execute(&mut *tx)
                    .await?;
            }
            let has_v2 = sqlx::query("SELECT version FROM upstream_migrations WHERE version=2")
                .fetch_optional(&mut *tx)
                .await?
                .is_some();
            if !has_v2 {
                let default_policy = sqlx::query_scalar::<_, String>(
                    "SELECT data_json FROM model_route_policies WHERE model_name='*'",
                )
                .fetch_optional(&mut *tx)
                .await?
                .and_then(|raw| serde_json::from_str::<RoutePolicy>(&raw).ok());
                let default_sticky = default_policy.as_ref().is_none_or(|p| p.sticky);
                let default_failover = default_policy.as_ref().is_none_or(|p| p.failover);

                let existing_rows: Vec<String> =
                    sqlx::query_scalar("SELECT data_json FROM model_route_policies")
                        .fetch_all(&mut *tx)
                        .await?;
                let mut existing_policies = HashMap::new();
                for raw in existing_rows {
                    let policy: RoutePolicy =
                        serde_json::from_str(&raw).map_err(|e| DbError::new(e.to_string()))?;
                    existing_policies.insert(policy.model_name.clone(), policy);
                }

                let alias_rows = sqlx::query(
                    "SELECT id, name, enabled, mode FROM model_aliases ORDER BY id ASC",
                )
                .fetch_all(&mut *tx)
                .await?;
                let target_rows = sqlx::query(
                    "SELECT alias_id, provider_id, upstream_model, enabled, priority, weight \
                     FROM model_alias_targets \
                     ORDER BY alias_id ASC, priority ASC, weight DESC, id ASC",
                )
                .fetch_all(&mut *tx)
                .await?;
                let mut targets_by_alias: HashMap<i64, Vec<LegacyAliasTargetRow>> = HashMap::new();
                for row in target_rows {
                    targets_by_alias
                        .entry(row.get("alias_id"))
                        .or_default()
                        .push(LegacyAliasTargetRow {
                            provider_id: row.get("provider_id"),
                            upstream_model: row.get("upstream_model"),
                            enabled: row.get("enabled"),
                            priority: row.get("priority"),
                            weight: row.get("weight"),
                        });
                }

                let mut migrated_aliases = Vec::new();
                for row in alias_rows {
                    let alias_id: i64 = row.get("id");
                    let alias_name: String = row.get("name");
                    let trimmed = alias_name.trim();
                    if trimmed.is_empty() || trimmed == "*" {
                        continue;
                    }
                    let alias_enabled: bool = row.get("enabled");
                    let alias_mode: String = row.get("mode");
                    let normalized_mode = if alias_mode == "weighted" {
                        "weighted"
                    } else {
                        "ordered"
                    };
                    let alias_targets = dedupe_legacy_alias_targets(
                        trimmed,
                        targets_by_alias
                            .get(&alias_id)
                            .map(Vec::as_slice)
                            .unwrap_or(&[]),
                    );
                    let unified = if let Some(mut explicit) = existing_policies.remove(trimmed) {
                        let by_provider = alias_targets
                            .into_iter()
                            .map(|target| (target.provider_id, target))
                            .collect::<HashMap<_, _>>();
                        explicit.enabled = alias_enabled;
                        for target in &mut explicit.targets {
                            if let Some(mapped) = by_provider.get(&target.provider_id) {
                                target.upstream_model = mapped.upstream_model.clone();
                                target.enabled = mapped.enabled;
                            }
                        }
                        explicit
                    } else {
                        RoutePolicy {
                            model_name: trimmed.to_string(),
                            enabled: alias_enabled,
                            mode: normalized_mode.to_string(),
                            sticky: default_sticky,
                            failover: default_failover,
                            model_fallback: false,
                            targets: alias_targets,
                        }
                    };
                    let data =
                        serde_json::to_string(&unified).map_err(|e| DbError::new(e.to_string()))?;
                    sqlx::query(
                        "INSERT INTO model_route_policies VALUES ($1,$2) \
                         ON CONFLICT(model_name) DO UPDATE SET data_json=excluded.data_json",
                    )
                    .bind(&unified.model_name)
                    .bind(data)
                    .execute(&mut *tx)
                    .await?;
                    migrated_aliases.push(unified.model_name);
                }

                let v2_report = json!({
                    "version": 2,
                    "created_at_ms": crate::util::now_ms(),
                    "migrated_aliases": migrated_aliases,
                });
                sqlx::query("INSERT INTO upstream_migrations VALUES (2,$1)")
                    .bind(v2_report.to_string())
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
            Ok::<(), DbError>(())
        })?;
        match self {
            Database::Sqlite(pool) => {
                if !super::sqlite_column_exists(pool, "upstream_request_options", "proxy_url_enc")
                    .await?
                {
                    sqlx::query(
                        "ALTER TABLE upstream_request_options ADD COLUMN proxy_url_enc TEXT",
                    )
                    .execute(pool)
                    .await?;
                }
                if !super::sqlite_column_exists(pool, "upstream_request_options", "cost_multiplier")
                    .await?
                {
                    sqlx::query(
                        "ALTER TABLE upstream_request_options ADD COLUMN cost_multiplier TEXT",
                    )
                    .execute(pool)
                    .await?;
                }
            }
            Database::Postgres(pool) => {
                sqlx::query(
                    "ALTER TABLE upstream_request_options ADD COLUMN IF NOT EXISTS proxy_url_enc TEXT",
                )
                .execute(pool)
                .await?;
                sqlx::query(
                    "ALTER TABLE upstream_request_options ADD COLUMN IF NOT EXISTS cost_multiplier TEXT",
                )
                .execute(pool)
                .await?;
            }
        }
        Ok(())
    }
    pub async fn delete_upstream_provider(&self, id: i64) -> Result<bool, DbError> {
        with_pool!(self, pool, {
            let mut tx = pool
                .begin_with(if matches!(self, Self::Sqlite(_)) {
                    "BEGIN IMMEDIATE"
                } else {
                    "BEGIN"
                })
                .await?;
            let query = if matches!(self, Self::Postgres(_)) {
                "SELECT data_json FROM model_route_policies ORDER BY model_name FOR UPDATE"
            } else {
                "SELECT data_json FROM model_route_policies ORDER BY model_name"
            };
            let policies: Vec<String> = sqlx::query_scalar(query).fetch_all(&mut *tx).await?;
            for data in policies {
                let mut policy: RoutePolicy =
                    serde_json::from_str(&data).map_err(|e| DbError::new(e.to_string()))?;
                if policy.targets.iter().any(|t| t.provider_id == id) {
                    policy.targets.retain(|t| t.provider_id != id);
                    let data =
                        serde_json::to_string(&policy).map_err(|e| DbError::new(e.to_string()))?;
                    sqlx::query("UPDATE model_route_policies SET data_json=$1 WHERE model_name=$2")
                        .bind(data)
                        .bind(&policy.model_name)
                        .execute(&mut *tx)
                        .await?;
                }
            }
            let deleted = sqlx::query("DELETE FROM upstream_providers WHERE id=$1")
                .bind(id)
                .execute(&mut *tx)
                .await?
                .rows_affected()
                > 0;
            tx.commit().await?;
            if deleted {
                super::bump_stats_generation();
            }
            Ok(deleted)
        })
    }
    pub async fn request_options(
        &self,
        master_key: &str,
    ) -> Result<HashMap<i64, UpstreamRequestOptions>, DbError> {
        with_pool!(self, pool, {
            let rows = sqlx::query(
                "SELECT provider_id, timeout_ms, endpoint_failover, proxy_url_enc, cost_multiplier FROM upstream_request_options",
            )
            .fetch_all(pool)
            .await?;
            let mut out = HashMap::with_capacity(rows.len());
            for r in rows {
                let provider_id: i64 = r.get("provider_id");
                let timeout_ms = r.get::<Option<i64>, _>("timeout_ms").map(|n| n as u64);
                let endpoint_failover: bool = r.get("endpoint_failover");
                let proxy_url = match r.get::<Option<String>, _>("proxy_url_enc") {
                    Some(enc) if !enc.trim().is_empty() => {
                        let decrypted = crate::crypto::decrypt_secret(master_key, &enc)
                            .map_err(|e| DbError::new(e.to_string()))?;
                        let trimmed = decrypted.trim().to_string();
                        (!trimmed.is_empty()).then_some(trimmed)
                    }
                    _ => None,
                };
                let cost_multiplier = r
                    .get::<Option<String>, _>("cost_multiplier")
                    .and_then(|raw| Decimal::from_str(raw.trim()).ok())
                    .filter(|d| *d > Decimal::ZERO);
                out.insert(
                    provider_id,
                    UpstreamRequestOptions {
                        timeout_ms,
                        endpoint_failover,
                        proxy_url,
                        cost_multiplier,
                    },
                );
            }
            Ok(out)
        })
    }
    pub async fn save_request_options(
        &self,
        master_key: &str,
        id: i64,
        options: &UpstreamRequestOptions,
    ) -> Result<(), DbError> {
        let proxy_url_enc = match options
            .proxy_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(url) => Some(
                crate::crypto::encrypt_secret(master_key, url)
                    .map_err(|e| DbError::new(e.to_string()))?,
            ),
            None => None,
        };
        let cost_multiplier = options
            .cost_multiplier
            .filter(|d| *d > Decimal::ZERO && *d != Decimal::ONE)
            .map(|d| d.normalize().to_string());
        with_pool!(self, pool, {
            sqlx::query(
                "INSERT INTO upstream_request_options (provider_id, timeout_ms, endpoint_failover, proxy_url_enc, cost_multiplier) \
                 VALUES ($1,$2,$3,$4,$5) \
                 ON CONFLICT(provider_id) DO UPDATE SET \
                 timeout_ms=excluded.timeout_ms, \
                 endpoint_failover=excluded.endpoint_failover, \
                 proxy_url_enc=excluded.proxy_url_enc, \
                 cost_multiplier=excluded.cost_multiplier",
            )
            .bind(id)
            .bind(options.timeout_ms.map(|n| n as i64))
            .bind(options.endpoint_failover)
            .bind(proxy_url_enc)
            .bind(cost_multiplier)
            .execute(pool)
            .await?;
            Ok(())
        })
    }
    pub async fn allowed_provider_ids(&self, id: i64) -> Result<Vec<i64>, DbError> {
        with_pool!(self, pool, {
            Ok(sqlx::query_scalar("SELECT provider_id FROM api_key_allowed_providers WHERE api_key_id=$1 ORDER BY provider_id").bind(id).fetch_all(pool).await?)
        })
    }
    pub async fn list_all_allowed_provider_ids(&self) -> Result<HashMap<i64, Vec<i64>>, DbError> {
        with_pool!(self, pool, {
            let rows = sqlx::query(
                "SELECT api_key_id, provider_id FROM api_key_allowed_providers ORDER BY api_key_id, provider_id",
            )
            .fetch_all(pool)
            .await?;
            let mut out: HashMap<i64, Vec<i64>> = HashMap::new();
            for row in rows {
                out.entry(row.get("api_key_id"))
                    .or_default()
                    .push(row.get("provider_id"));
            }
            Ok(out)
        })
    }
    pub async fn authorization_is_direct(&self, id: i64) -> Result<bool, DbError> {
        with_pool!(self, pool, {
            Ok(sqlx::query_scalar::<_, bool>(
                "SELECT direct FROM api_key_authorization WHERE api_key_id=$1",
            )
            .bind(id)
            .fetch_optional(pool)
            .await?
            .unwrap_or(false))
        })
    }
    pub async fn replace_allowed_providers(&self, id: i64, ids: &[i64]) -> Result<(), DbError> {
        with_pool!(self, pool, {
            let mut tx = pool
                .begin_with(if matches!(self, Self::Sqlite(_)) {
                    "BEGIN IMMEDIATE"
                } else {
                    "BEGIN"
                })
                .await?;
            sqlx::query("INSERT INTO api_key_authorization VALUES ($1,TRUE) ON CONFLICT(api_key_id) DO UPDATE SET direct=TRUE").bind(id).execute(&mut *tx).await?;
            sqlx::query("DELETE FROM api_key_allowed_providers WHERE api_key_id=$1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            for provider_id in ids {
                sqlx::query("INSERT INTO api_key_allowed_providers VALUES ($1,$2)")
                    .bind(id)
                    .bind(provider_id)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
            Ok(())
        })
    }
    /// Only compatibility-owned keys follow legacy group writes.
    pub async fn refresh_compat_authorizations(&self) -> Result<(), DbError> {
        with_pool!(self, pool, {
            let mut tx = pool
                .begin_with(if matches!(self, Self::Sqlite(_)) {
                    "BEGIN IMMEDIATE"
                } else {
                    "BEGIN"
                })
                .await?;
            sqlx::query("INSERT INTO api_key_authorization (api_key_id) SELECT id FROM api_keys WHERE TRUE ON CONFLICT(api_key_id) DO NOTHING").execute(&mut *tx).await?;
            sqlx::query("DELETE FROM api_key_allowed_providers WHERE api_key_id IN (SELECT api_key_id FROM api_key_authorization WHERE direct=FALSE)").execute(&mut *tx).await?;
            sqlx::query("INSERT INTO api_key_allowed_providers SELECT DISTINCT k.api_key_id,p.provider_id FROM provider_group_api_keys k JOIN provider_group_providers p ON p.group_id=k.group_id JOIN api_key_authorization a ON a.api_key_id=k.api_key_id WHERE a.direct=FALSE").execute(&mut *tx).await?;
            tx.commit().await?;
            Ok(())
        })
    }
    pub async fn route_policies(&self) -> Result<HashMap<String, RoutePolicy>, DbError> {
        with_pool!(self, pool, {
            let rows: Vec<String> =
                sqlx::query_scalar("SELECT data_json FROM model_route_policies")
                    .fetch_all(pool)
                    .await?;
            rows.into_iter()
                .map(|s| {
                    let p: RoutePolicy =
                        serde_json::from_str(&s).map_err(|e| DbError::new(e.to_string()))?;
                    Ok((p.model_name.clone(), p))
                })
                .collect()
        })
    }
    pub async fn adapt_legacy_route(
        &self,
        model: &str,
        enabled: bool,
        ids: &[i64],
    ) -> Result<(), DbError> {
        if !enabled || ids.is_empty() {
            return with_pool!(self, pool, {
                sqlx::query(
                    "DELETE FROM model_route_policies WHERE model_name=$1 AND model_name<>'*'",
                )
                .bind(model)
                .execute(pool)
                .await?;
                Ok(())
            });
        }
        let policies = self.route_policies().await?;
        if let Some(default) = policies.get("*") {
            let mut policy = default.clone();
            policy.model_name = model.into();
            policy.targets.retain(|t| ids.contains(&t.provider_id));
            self.save_route_policy(&policy).await?;
        }
        Ok(())
    }
    pub async fn update_default_route_target(
        &self,
        id: i64,
        priority: i32,
        weight: i32,
        legacy_weighted: bool,
    ) -> Result<(), DbError> {
        with_pool!(self, pool, {
            let mut tx = pool
                .begin_with(if matches!(self, Self::Sqlite(_)) {
                    "BEGIN IMMEDIATE"
                } else {
                    "BEGIN"
                })
                .await?;
            let query = if matches!(self, Self::Postgres(_)) {
                "SELECT data_json FROM model_route_policies WHERE model_name='*' FOR UPDATE"
            } else {
                "SELECT data_json FROM model_route_policies WHERE model_name='*'"
            };
            let data: String = sqlx::query_scalar(query).fetch_one(&mut *tx).await?;
            let mut p: RoutePolicy =
                serde_json::from_str(&data).map_err(|e| DbError::new(e.to_string()))?;
            p.targets.retain(|t| t.provider_id != id);
            p.targets.push(RouteTarget {
                provider_id: id,
                upstream_model: None,
                enabled: true,
                priority,
                weight,
            });
            if legacy_weighted {
                p.mode = "weighted".into();
            }
            let data = serde_json::to_string(&p).map_err(|e| DbError::new(e.to_string()))?;
            sqlx::query("UPDATE model_route_policies SET data_json=$1 WHERE model_name='*'")
                .bind(data)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            Ok(())
        })
    }
    pub async fn save_route_policy(&self, p: &RoutePolicy) -> Result<(), DbError> {
        let data = serde_json::to_string(p).map_err(|e| DbError::new(e.to_string()))?;
        with_pool!(self, pool, {
            sqlx::query("INSERT INTO model_route_policies VALUES ($1,$2) ON CONFLICT(model_name) DO UPDATE SET data_json=excluded.data_json").bind(&p.model_name).bind(data).execute(pool).await?;
            Ok(())
        })
    }
    pub async fn save_route_policy_atomic(
        &self,
        policy: &RoutePolicy,
        previous_model_name: Option<&str>,
        create_only: bool,
    ) -> Result<RoutePolicySaveOutcome, DbError> {
        let data = serde_json::to_string(policy).map_err(|e| DbError::new(e.to_string()))?;
        let renaming = previous_model_name.filter(|prev| *prev != policy.model_name);
        with_pool!(self, pool, {
            let mut tx = pool
                .begin_with(if matches!(self, Self::Sqlite(_)) {
                    "BEGIN IMMEDIATE"
                } else {
                    "BEGIN"
                })
                .await?;
            if renaming.is_some() || create_only {
                let exists =
                    sqlx::query("SELECT model_name FROM model_route_policies WHERE model_name=$1")
                        .bind(&policy.model_name)
                        .fetch_optional(&mut *tx)
                        .await?
                        .is_some();
                if exists {
                    tx.rollback().await?;
                    return Ok(RoutePolicySaveOutcome::Conflict);
                }
            }
            if let Some(prev) = renaming {
                sqlx::query(
                    "DELETE FROM model_route_policies WHERE model_name=$1 AND model_name<>'*'",
                )
                .bind(prev)
                .execute(&mut *tx)
                .await?;
                sqlx::query("DELETE FROM model_aliases WHERE name=$1")
                    .bind(prev)
                    .execute(&mut *tx)
                    .await?;
            }
            sqlx::query(
                "INSERT INTO model_route_policies VALUES ($1,$2) \
                 ON CONFLICT(model_name) DO UPDATE SET data_json=excluded.data_json",
            )
            .bind(&policy.model_name)
            .bind(data)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(RoutePolicySaveOutcome::Saved)
        })
    }
    pub async fn delete_route_policy(&self, model_name: &str) -> Result<(), DbError> {
        with_pool!(self, pool, {
            let mut tx = pool
                .begin_with(if matches!(self, Self::Sqlite(_)) {
                    "BEGIN IMMEDIATE"
                } else {
                    "BEGIN"
                })
                .await?;
            sqlx::query("DELETE FROM model_route_policies WHERE model_name=$1 AND model_name<>'*'")
                .bind(model_name)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM model_aliases WHERE name=$1")
                .bind(model_name)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            Ok(())
        })
    }
    pub async fn sync_model_alias_to_route_policy(
        &self,
        alias_id: i64,
        previous_name: Option<&str>,
    ) -> Result<(), DbError> {
        with_pool!(self, pool, {
            let mut tx = pool
                .begin_with(if matches!(self, Self::Sqlite(_)) {
                    "BEGIN IMMEDIATE"
                } else {
                    "BEGIN"
                })
                .await?;
            let alias = sqlx::query("SELECT name, enabled, mode FROM model_aliases WHERE id=$1")
                .bind(alias_id)
                .fetch_optional(&mut *tx)
                .await?;
            let current_name = alias.as_ref().map(|row| row.get::<String, _>("name"));
            if let Some(prev) = previous_name
                && prev != "*"
                && current_name.as_deref() != Some(prev)
            {
                sqlx::query(
                    "DELETE FROM model_route_policies WHERE model_name=$1 AND model_name<>'*'",
                )
                .bind(prev)
                .execute(&mut *tx)
                .await?;
            }
            let Some(row) = alias else {
                tx.commit().await?;
                return Ok(());
            };
            let name: String = row.get("name");
            let trimmed = name.trim();
            if trimmed.is_empty() || trimmed == "*" {
                tx.commit().await?;
                return Ok(());
            }
            let existing = sqlx::query_scalar::<_, String>(
                "SELECT data_json FROM model_route_policies WHERE model_name=$1",
            )
            .bind(trimmed)
            .fetch_optional(&mut *tx)
            .await?
            .and_then(|raw| serde_json::from_str::<RoutePolicy>(&raw).ok());
            let default_policy = if existing.is_none() {
                sqlx::query_scalar::<_, String>(
                    "SELECT data_json FROM model_route_policies WHERE model_name='*'",
                )
                .fetch_optional(&mut *tx)
                .await?
                .and_then(|raw| serde_json::from_str::<RoutePolicy>(&raw).ok())
            } else {
                None
            };
            let sticky = existing
                .as_ref()
                .or(default_policy.as_ref())
                .is_none_or(|p| p.sticky);
            let failover = existing
                .as_ref()
                .or(default_policy.as_ref())
                .is_none_or(|p| p.failover);
            let target_rows = sqlx::query(
                "SELECT provider_id, upstream_model, enabled, priority, weight \
                 FROM model_alias_targets \
                 WHERE alias_id=$1 \
                 ORDER BY priority ASC, weight DESC, id ASC",
            )
            .bind(alias_id)
            .fetch_all(&mut *tx)
            .await?;
            let legacy_rows = target_rows
                .into_iter()
                .map(|r| LegacyAliasTargetRow {
                    provider_id: r.get("provider_id"),
                    upstream_model: r.get("upstream_model"),
                    enabled: r.get("enabled"),
                    priority: r.get("priority"),
                    weight: r.get("weight"),
                })
                .collect::<Vec<_>>();
            let mode: String = row.get("mode");
            let policy = RoutePolicy {
                model_name: trimmed.to_string(),
                enabled: row.get("enabled"),
                mode: if mode == "weighted" {
                    "weighted".to_string()
                } else {
                    "ordered".to_string()
                },
                sticky,
                failover,
                model_fallback: false,
                targets: dedupe_legacy_alias_targets(trimmed, &legacy_rows),
            };
            let data = serde_json::to_string(&policy).map_err(|e| DbError::new(e.to_string()))?;
            sqlx::query(
                "INSERT INTO model_route_policies VALUES ($1,$2) \
                 ON CONFLICT(model_name) DO UPDATE SET data_json=excluded.data_json",
            )
            .bind(&policy.model_name)
            .bind(data)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(())
        })
    }
    pub async fn migration_report(&self) -> Result<serde_json::Value, DbError> {
        with_pool!(self, pool, {
            let data: String =
                sqlx::query_scalar("SELECT report_json FROM upstream_migrations WHERE version=1")
                    .fetch_one(pool)
                    .await?;
            serde_json::from_str(&data).map_err(|e| DbError::new(e.to_string()))
        })
    }
    pub async fn record_model_sync(
        &self,
        id: i64,
        started_at_ms: i64,
        status: u16,
    ) -> Result<(), DbError> {
        with_pool!(self, pool, {
            let success = (200..300).contains(&status);
            let error = (!success).then(|| {
                format!("Model synchronization failed (HTTP {status}); previous inventory retained")
            });
            sqlx::query("INSERT INTO upstream_sync_state (provider_id,last_attempt_ms,last_success_ms,error) VALUES ($1,$2,CASE WHEN $3 THEN $4 ELSE NULL END,$5) ON CONFLICT(provider_id) DO UPDATE SET last_attempt_ms=excluded.last_attempt_ms,last_success_ms=CASE WHEN $3 THEN excluded.last_success_ms ELSE upstream_sync_state.last_success_ms END,error=excluded.error").bind(id).bind(started_at_ms).bind(success).bind(crate::util::now_ms()).bind(error).execute(pool).await?;
            Ok(())
        })
    }
    pub async fn model_sync_states(&self) -> Result<HashMap<i64, serde_json::Value>, DbError> {
        with_pool!(self, pool, {
            Ok(sqlx::query("SELECT * FROM upstream_sync_state").fetch_all(pool).await?.iter().map(|r| (r.get("provider_id"),json!({"last_attempt_ms":r.get::<Option<i64>,_>("last_attempt_ms"),"last_success_ms":r.get::<Option<i64>,_>("last_success_ms"),"error":r.get::<Option<String>,_>("error")}))).collect())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn migration_unions_groups_preserves_direct_permissions_and_freezes_weights_once() {
        assert_permission_migration(Database::connect("sqlite::memory:", 1).await.unwrap()).await;
    }
    #[tokio::test]
    #[ignore = "requires isolated TEST_POSTGRES_DSN"]
    async fn postgres_permission_migration_is_atomic_and_idempotent() {
        let dsn = std::env::var("TEST_POSTGRES_DSN").expect("isolated database DSN");
        assert_permission_migration(Database::connect(&dsn, 2).await.unwrap()).await;
    }
    async fn assert_permission_migration(db: Database) {
        db.migrate().await.unwrap();
        with_pool!(&db, pool, {
            sqlx::raw_sql("DELETE FROM upstream_migrations; DELETE FROM model_route_policies;
INSERT INTO upstream_providers (id,name,provider_type,enabled,priority,weight,supports_include_usage,created_at_ms,updated_at_ms) VALUES (1,'a','openai',TRUE,100,3,TRUE,0,0),(2,'b','openai',FALSE,200,2,TRUE,0,0);
INSERT INTO api_keys (id,key_hash,name,enabled,log_enabled,created_at_ms,updated_at_ms) VALUES (1,'hash','client',TRUE,TRUE,0,0),(2,'empty','empty',TRUE,TRUE,0,0);
INSERT INTO provider_groups (id,name,normalized_name,is_default,created_at_ms,updated_at_ms) VALUES (10,'a','a',FALSE,0,0),(11,'b','b',FALSE,0,0);
INSERT INTO provider_group_providers VALUES (10,1,2,0,0),(11,1,NULL,0,0),(11,2,NULL,0,0);
INSERT INTO provider_group_api_keys VALUES (10,1,0),(11,1,0);
INSERT INTO model_routes (id,model_name,enabled,created_at_ms,updated_at_ms) VALUES (1,'explicit-model',TRUE,0,0);
INSERT INTO model_route_providers VALUES (1,1);
INSERT INTO model_aliases VALUES (1,'alias',TRUE,'weighted',0,0);
INSERT INTO model_alias_targets VALUES (1,1,1,'model',TRUE,100,4,0,0);").execute(pool).await.unwrap();
        });
        // An incompatible legacy model name forces a mid-migration failure; no permissions or
        // version marker may escape the transaction, on either database engine.
        with_pool!(&db, pool, {
            sqlx::raw_sql("INSERT INTO model_routes (id,model_name,enabled,created_at_ms,updated_at_ms) VALUES (2,'*',TRUE,0,0); INSERT INTO model_route_providers VALUES (2,1);").execute(pool).await.unwrap();
        });
        assert!(db.migrate_upstream_config().await.is_err());
        assert!(db.allowed_provider_ids(1).await.unwrap().is_empty());
        assert!(db.route_policies().await.unwrap().is_empty());
        assert_eq!(
            db.list_model_alias_targets(None).await.unwrap()[0].weight,
            4
        );
        with_pool!(&db, pool, {
            sqlx::query("DELETE FROM model_routes WHERE id=2")
                .execute(pool)
                .await
                .unwrap();
        });
        db.migrate_upstream_config().await.unwrap();
        assert_eq!(db.allowed_provider_ids(1).await.unwrap(), vec![1, 2]);
        let policies = db.route_policies().await.unwrap();
        assert_eq!(policies["explicit-model"].targets.len(), 1);
        assert_eq!(policies["explicit-model"].targets[0].provider_id, 1);
        // Migration v2 merges legacy model_aliases into model_route_policies with frozen weights.
        assert_eq!(policies["alias"].mode, "weighted");
        assert_eq!(policies["alias"].targets.len(), 1);
        assert_eq!(policies["alias"].targets[0].provider_id, 1);
        assert_eq!(
            policies["alias"].targets[0].upstream_model.as_deref(),
            Some("model")
        );
        assert_eq!(policies["alias"].targets[0].weight, 12);
        assert_eq!(
            db.migration_report().await.unwrap()["ordering_changes"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert!(db.allowed_provider_ids(2).await.unwrap().is_empty());
        assert_eq!(
            db.list_model_alias_targets(None).await.unwrap()[0].weight,
            12
        );
        assert_eq!(
            db.migration_report().await.unwrap()["removed_priority_overrides"][0]["api_key_id"],
            1
        );
        db.replace_allowed_providers(1, &[2]).await.unwrap();
        db.refresh_compat_authorizations().await.unwrap();
        db.migrate_upstream_config().await.unwrap();
        assert_eq!(db.allowed_provider_ids(1).await.unwrap(), vec![2]);
        assert_eq!(
            db.list_model_alias_targets(None).await.unwrap()[0].weight,
            12
        );
        assert!(db.replace_allowed_providers(1, &[999]).await.is_err());
        assert_eq!(db.allowed_provider_ids(1).await.unwrap(), vec![2]);
        db.replace_allowed_providers(1, &[]).await.unwrap();
        assert!(db.allowed_provider_ids(1).await.unwrap().is_empty());
        db.delete_upstream_provider(1).await.unwrap();
        assert!(
            db.route_policies()
                .await
                .unwrap()
                .values()
                .all(|p| p.targets.iter().all(|t| t.provider_id != 1))
        );
    }
    #[tokio::test]
    async fn failed_sync_preserves_last_success_and_options_persist() {
        let db = Database::connect("sqlite::memory:", 1).await.unwrap();
        db.migrate().await.unwrap();
        let Database::Sqlite(pool) = &db else {
            unreachable!()
        };
        sqlx::query("INSERT INTO upstream_providers (id,name,provider_type,enabled,priority,weight,supports_include_usage,created_at_ms,updated_at_ms) VALUES (1,'a','openai',TRUE,100,1,TRUE,0,0)").execute(pool).await.unwrap();
        db.record_model_sync(1, 123, 200).await.unwrap();
        let success = db.model_sync_states().await.unwrap()[&1]["last_success_ms"].clone();
        db.record_model_sync(1, 456, 503).await.unwrap();
        let states = db.model_sync_states().await.unwrap();
        assert_eq!(states[&1]["last_success_ms"], success);
        assert_eq!(states[&1]["last_attempt_ms"], 456);
        assert!(states[&1]["error"].is_string());
        let opts = UpstreamRequestOptions {
            timeout_ms: Some(1234),
            endpoint_failover: false,
            proxy_url: Some("socks5h://u:p@127.0.0.1:1080".to_string()),
            cost_multiplier: Some(Decimal::new(5, 1)),
        };
        db.save_request_options("test-master", 1, &opts)
            .await
            .unwrap();
        assert_eq!(db.request_options("test-master").await.unwrap()[&1], opts);
    }

    #[tokio::test]
    async fn atomic_route_policy_rename_conflict_delete_and_legacy_alias_sync() {
        let db = Database::connect("sqlite::memory:", 1).await.unwrap();
        db.migrate().await.unwrap();
        let Database::Sqlite(pool) = &db else {
            unreachable!()
        };
        sqlx::query("INSERT INTO upstream_providers (id,name,provider_type,enabled,priority,weight,supports_include_usage,created_at_ms,updated_at_ms) VALUES (1,'a','openai',TRUE,100,1,TRUE,0,0),(2,'b','openai',TRUE,100,1,TRUE,0,0)").execute(pool).await.unwrap();

        let first = RoutePolicy {
            model_name: "model-a[1m]".into(),
            enabled: true,
            mode: "ordered".into(),
            sticky: true,
            failover: true,
            model_fallback: false,
            targets: vec![RouteTarget {
                provider_id: 1,
                upstream_model: Some("model-a".into()),
                enabled: true,
                priority: 10,
                weight: 1,
            }],
        };
        assert_eq!(
            db.save_route_policy_atomic(&first, None, true)
                .await
                .unwrap(),
            RoutePolicySaveOutcome::Saved
        );
        assert_eq!(
            db.save_route_policy_atomic(&first, None, true)
                .await
                .unwrap(),
            RoutePolicySaveOutcome::Conflict
        );

        let renamed = RoutePolicy {
            model_name: "model-a-long".into(),
            ..first.clone()
        };
        assert_eq!(
            db.save_route_policy_atomic(&renamed, Some("model-a[1m]"), false)
                .await
                .unwrap(),
            RoutePolicySaveOutcome::Saved
        );
        let policies = db.route_policies().await.unwrap();
        assert!(!policies.contains_key("model-a[1m]"));
        assert_eq!(
            policies["model-a-long"].targets[0]
                .upstream_model
                .as_deref(),
            Some("model-a")
        );

        // Legacy alias writes stay synchronized with model_route_policies.
        let alias_id = db
            .insert_model_alias("legacy-alias", true, "weighted", 1)
            .await
            .unwrap();
        db.insert_model_alias_target(alias_id, 2, "real-b", true, 20, 5, 1)
            .await
            .unwrap();
        db.sync_model_alias_to_route_policy(alias_id, None)
            .await
            .unwrap();
        let synced = db.route_policies().await.unwrap();
        assert_eq!(synced["legacy-alias"].mode, "weighted");
        assert_eq!(synced["legacy-alias"].targets[0].provider_id, 2);
        assert_eq!(
            synced["legacy-alias"].targets[0].upstream_model.as_deref(),
            Some("real-b")
        );

        // Deleting a route policy also clears the legacy alias row.
        db.delete_route_policy("legacy-alias").await.unwrap();
        assert!(
            !db.route_policies()
                .await
                .unwrap()
                .contains_key("legacy-alias")
        );
        assert!(db.list_model_aliases().await.unwrap().is_empty());
    }

    #[test]
    fn wildcard_model_matching_specificity_and_model_fallback_default_off() {
        assert!(is_valid_wildcard_model_name("gpt-5*"));
        assert!(is_valid_wildcard_model_name("claude-*-sonnet"));
        assert!(!is_valid_wildcard_model_name("gpt-5.4"));
        assert!(!is_valid_wildcard_model_name("*"));
        assert!(!is_valid_wildcard_model_name("**"));
        assert!(!is_valid_wildcard_model_name("   "));

        assert!(model_pattern_matches("gpt-5*", "gpt-5"));
        assert!(model_pattern_matches("gpt-5*", "gpt-5.4-preview"));
        assert!(!model_pattern_matches("gpt-5*", "gpt-4o"));
        assert!(model_pattern_matches(
            "claude-*-sonnet",
            "claude-3-7-sonnet"
        ));
        assert!(!model_pattern_matches("claude-*-sonnet", "claude-3-7-opus"));

        let legacy_json = r#"{"model_name":"gpt-main","enabled":true,"mode":"ordered","sticky":true,"failover":true,"targets":[{"provider_id":1,"upstream_model":"gpt-5.4","enabled":true,"priority":10,"weight":1}]}"#;
        let parsed: RoutePolicy = serde_json::from_str(legacy_json).unwrap();
        assert!(
            !parsed.model_fallback,
            "model_fallback must default to false"
        );

        let mk = |name: &str, enabled: bool| RoutePolicy {
            model_name: name.to_string(),
            enabled,
            mode: "ordered".to_string(),
            sticky: true,
            failover: true,
            model_fallback: false,
            targets: vec![RouteTarget {
                provider_id: 1,
                upstream_model: None,
                enabled: true,
                priority: 10,
                weight: 1,
            }],
        };
        let mut policies = HashMap::new();
        policies.insert("*".to_string(), mk("*", true));
        policies.insert("gpt-*".to_string(), mk("gpt-*", true));
        policies.insert("gpt-5*".to_string(), mk("gpt-5*", true));
        policies.insert("gpt-5.4-*".to_string(), mk("gpt-5.4-*", false));
        policies.insert("gpt-5.4".to_string(), mk("gpt-5.4", true));

        assert_eq!(
            resolve_matching_policy(&policies, "gpt-5.4").map(|p| p.model_name.as_str()),
            Some("gpt-5.4")
        );
        // Disabled wildcard "gpt-5.4-*" must be skipped in favor of enabled "gpt-5*".
        assert_eq!(
            resolve_matching_policy(&policies, "gpt-5.4-mini").map(|p| p.model_name.as_str()),
            Some("gpt-5*")
        );
        assert_eq!(
            resolve_matching_policy(&policies, "gpt-4o").map(|p| p.model_name.as_str()),
            Some("gpt-*")
        );
        assert!(resolve_matching_policy(&policies, "gemini-2.5-pro").is_none());
    }
}
