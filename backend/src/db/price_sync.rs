use super::{Database, DbError};
use crate::price_sync::{CatalogMatcher, CatalogModel, Conflict, Counts, Job};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::{BTreeMap, BTreeSet, HashSet};

#[derive(Clone, Debug, serde::Serialize)]
pub struct CloudDisplayMeta {
    pub display_name: Box<str>,
    pub brand: Box<str>,
    pub aliases: Box<[Box<str>]>,
    pub quote_provider: Box<str>,
    pub adaptation: Box<str>,
    pub present: bool,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct PriceSourceMeta {
    pub source: Box<str>,
    pub source_version: Option<Box<str>>,
}

#[derive(serde::Deserialize)]
struct CloudDisplayRow {
    display_name: String,
    brand: String,
    #[serde(default)]
    aliases: Vec<String>,
    quote_provider: String,
    adaptation: String,
}

fn parse_cloud_display_entry(data_json: &str, present: bool) -> Result<CloudDisplayMeta, DbError> {
    let m: CloudDisplayRow =
        serde_json::from_str(data_json).map_err(|e| DbError::new(e.to_string()))?;
    Ok(CloudDisplayMeta {
        display_name: m.display_name.into_boxed_str(),
        brand: m.brand.into_boxed_str(),
        aliases: m
            .aliases
            .into_iter()
            .map(String::into_boxed_str)
            .collect::<Vec<_>>()
            .into_boxed_slice(),
        quote_provider: m.quote_provider.into_boxed_str(),
        adaptation: m.adaptation.into_boxed_str(),
        present,
    })
}

// Both supported databases accept numbered parameters and SQL boolean literals.
macro_rules! with_pool {
    ($db:expr, $pool:ident, $body:block) => {
        match $db {
            Database::Sqlite($pool) => $body,
            Database::Postgres($pool) => $body,
        }
    };
}
impl Database {
    pub async fn migrate_price_sync(&self) -> Result<(), DbError> {
        match self {
            Database::Sqlite(pool) => {
                for (name, definition) in [
                    ("source", "TEXT NOT NULL DEFAULT 'manual'"),
                    ("source_version", "TEXT"),
                ] {
                    if !super::sqlite_column_exists(pool, "model_prices", name).await? {
                        sqlx::query(&format!(
                            "ALTER TABLE model_prices ADD COLUMN {name} {definition}"
                        ))
                        .execute(pool)
                        .await?;
                    }
                }
            }
            Database::Postgres(pool) => {
                sqlx::query("ALTER TABLE model_prices ADD COLUMN IF NOT EXISTS source TEXT NOT NULL DEFAULT 'manual', ADD COLUMN IF NOT EXISTS source_version TEXT").execute(pool).await?;
            }
        }
        with_pool!(self, pool, {
            sqlx::raw_sql("CREATE TABLE IF NOT EXISTS cloud_model_catalog (model_name TEXT PRIMARY KEY, data_json TEXT NOT NULL, source_version TEXT NOT NULL, present BOOLEAN NOT NULL DEFAULT TRUE);
CREATE TABLE IF NOT EXISTS price_sync_missing (model_name TEXT PRIMARY KEY, source_version TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS price_sync_jobs (id TEXT PRIMARY KEY, data_json TEXT NOT NULL, created_at_ms BIGINT NOT NULL);
CREATE TABLE IF NOT EXISTS price_sync_control (id INTEGER PRIMARY KEY, owner TEXT, lease_until_ms BIGINT NOT NULL DEFAULT 0, last_success_ms BIGINT, last_attempt_ms BIGINT, last_job_id TEXT, catalog_version TEXT, catalog_generation BIGINT NOT NULL DEFAULT 0);
INSERT INTO price_sync_control (id) VALUES (1) ON CONFLICT (id) DO NOTHING;").execute(pool).await?;
            Ok(())
        })
    }
    pub async fn sync_has_missing(&self, version: &str) -> Result<bool, DbError> {
        with_pool!(self, pool, {
            let row = sqlx::query("SELECT 1 FROM provider_models pm WHERE NOT EXISTS (SELECT 1 FROM model_prices p WHERE p.active=TRUE AND p.model_name=pm.upstream_model AND (p.provider_id IS NULL OR p.provider_id=pm.provider_id)) AND NOT EXISTS (SELECT 1 FROM price_sync_missing n WHERE n.model_name=pm.upstream_model AND n.source_version=$1) LIMIT 1").bind(version).fetch_optional(pool).await?;
            Ok(row.is_some())
        })
    }
    pub async fn sync_lease(&self, owner: &str, job_id: &str, now: i64) -> Result<bool, DbError> {
        with_pool!(self, pool, {
            Ok(sqlx::query("UPDATE price_sync_control SET owner=$1, last_job_id=$4, lease_until_ms=$2, last_attempt_ms=$3 WHERE id=1 AND lease_until_ms <= $3").bind(owner).bind(now+300_000).bind(now).bind(job_id).execute(pool).await?.rows_affected()==1)
        })
    }
    pub async fn sync_renew(&self, owner: &str, now: i64) -> Result<bool, DbError> {
        with_pool!(self, pool, {
            Ok(sqlx::query("UPDATE price_sync_control SET lease_until_ms=$1 WHERE id=1 AND owner=$2 AND lease_until_ms>$3").bind(now+300_000).bind(owner).bind(now).execute(pool).await?.rows_affected()==1)
        })
    }
    pub async fn sync_release(&self, owner: &str) -> Result<(), DbError> {
        with_pool!(self, pool, {
            sqlx::query("UPDATE price_sync_control SET owner=NULL, lease_until_ms=0 WHERE id=1 AND owner=$1").bind(owner).execute(pool).await?;
            Ok(())
        })
    }
    pub async fn sync_status(&self) -> Result<Value, DbError> {
        with_pool!(self, pool, {
            let r = sqlx::query("SELECT * FROM price_sync_control WHERE id=1")
                .fetch_one(pool)
                .await?;
            Ok(
                json!({"running": r.get::<i64,_>("lease_until_ms") > crate::util::now_ms(), "last_success_ms":r.get::<Option<i64>,_>("last_success_ms"),"last_attempt_ms":r.get::<Option<i64>,_>("last_attempt_ms"),"last_job_id":r.get::<Option<String>,_>("last_job_id"),"catalog_version":r.get::<Option<String>,_>("catalog_version"),"catalog_generation":r.get::<i64,_>("catalog_generation")}),
            )
        })
    }
    pub async fn save_sync_job(&self, job: &Job) -> Result<(), DbError> {
        let data = serde_json::to_string(job).map_err(|e| DbError::new(e.to_string()))?;
        with_pool!(self, pool, {
            sqlx::query("INSERT INTO price_sync_jobs (id,data_json,created_at_ms) VALUES ($1,$2,$3) ON CONFLICT(id) DO UPDATE SET data_json=excluded.data_json").bind(&job.id).bind(&data).bind(job.created_at_ms).execute(pool).await?;
            sqlx::query("DELETE FROM price_sync_jobs WHERE created_at_ms < $1")
                .bind(crate::util::now_ms() - 86_400_000)
                .execute(pool)
                .await?;
            Ok(())
        })
    }
    pub async fn sync_job(&self, id: &str) -> Result<Option<Job>, DbError> {
        with_pool!(self, pool, {
            let r = sqlx::query("SELECT data_json FROM price_sync_jobs WHERE id=$1")
                .bind(id)
                .fetch_optional(pool)
                .await?;
            r.map(|r| {
                serde_json::from_str(&r.get::<String, _>("data_json"))
                    .map_err(|e| DbError::new(e.to_string()))
            })
            .transpose()
        })
    }
    pub async fn cloud_display(&self) -> Result<BTreeMap<String, CloudDisplayMeta>, DbError> {
        with_pool!(self, pool, {
            let rows = sqlx::query("SELECT model_name,data_json,present FROM cloud_model_catalog")
                .fetch_all(pool)
                .await?;
            rows.into_iter()
                .map(|r| {
                    let meta = parse_cloud_display_entry(
                        &r.get::<String, _>("data_json"),
                        r.get::<bool, _>("present"),
                    )?;
                    Ok((r.get("model_name"), meta))
                })
                .collect()
        })
    }
    pub async fn cloud_display_for_models(
        &self,
        names: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, CloudDisplayMeta>, DbError> {
        if names.is_empty() {
            return Ok(BTreeMap::new());
        }
        if names.len() > 250 {
            let mut all = self.cloud_display().await?;
            all.retain(|name, _| names.contains(name));
            return Ok(all);
        }
        let placeholders = (1..=names.len())
            .map(|idx| format!("${idx}"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT model_name,data_json,present FROM cloud_model_catalog WHERE model_name IN ({placeholders})"
        );
        with_pool!(self, pool, {
            let mut query = sqlx::query(&sql).persistent(false);
            for name in names {
                query = query.bind(name);
            }
            let rows = query.fetch_all(pool).await?;
            rows.into_iter()
                .map(|r| {
                    let meta = parse_cloud_display_entry(
                        &r.get::<String, _>("data_json"),
                        r.get::<bool, _>("present"),
                    )?;
                    Ok((r.get("model_name"), meta))
                })
                .collect()
        })
    }
    pub async fn price_sources(&self) -> Result<BTreeMap<i64, PriceSourceMeta>, DbError> {
        with_pool!(self, pool, {
            Ok(
                sqlx::query("SELECT id,source,source_version FROM model_prices WHERE active=TRUE")
                    .fetch_all(pool)
                    .await?
                    .into_iter()
                    .map(|r| {
                        (
                            r.get("id"),
                            PriceSourceMeta {
                                source: r.get::<String, _>("source").into_boxed_str(),
                                source_version: r
                                    .get::<Option<String>, _>("source_version")
                                    .map(String::into_boxed_str),
                            },
                        )
                    })
                    .collect(),
            )
        })
    }
    pub async fn price_source_for_id(&self, id: i64) -> Result<Option<PriceSourceMeta>, DbError> {
        with_pool!(self, pool, {
            let row = sqlx::query("SELECT source,source_version FROM model_prices WHERE id=$1")
                .bind(id)
                .fetch_optional(pool)
                .await?;
            Ok(row.map(|r| PriceSourceMeta {
                source: r.get::<String, _>("source").into_boxed_str(),
                source_version: r
                    .get::<Option<String>, _>("source_version")
                    .map(String::into_boxed_str),
            }))
        })
    }
    pub async fn local_inventory_model_names(&self) -> Result<BTreeSet<String>, DbError> {
        let (provider_models, route_policies, aliases, alias_targets) = tokio::try_join!(
            self.list_all_provider_models(),
            self.route_policies(),
            self.list_model_aliases(),
            self.list_model_alias_targets(None),
        )?;
        let mut names = BTreeSet::new();
        let mut push = |raw: &str| {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && trimmed != "*" && !trimmed.contains('*') {
                names.insert(trimmed.to_string());
            }
        };
        for model in provider_models {
            push(&model.upstream_model);
            if let Some(alias) = model.alias.as_deref() {
                push(alias);
            }
        }
        for policy in route_policies.values() {
            if !policy.is_pattern() {
                push(&policy.model_name);
            }
            for target in &policy.targets {
                if let Some(upstream_model) = target.upstream_model.as_deref() {
                    push(upstream_model);
                }
            }
        }
        for alias in aliases {
            push(&alias.name);
        }
        for target in alias_targets {
            push(&target.upstream_model);
        }
        Ok(names)
    }

    pub async fn auto_match_missing_models_from_catalog(
        &self,
        now_ms: i64,
    ) -> Result<usize, DbError> {
        let local_names = self.local_inventory_model_names().await?;
        if local_names.is_empty() {
            return Ok(0);
        }
        let existing_global: HashSet<String> = with_pool!(self, pool, {
            sqlx::query("SELECT DISTINCT model_name FROM model_prices WHERE provider_id IS NULL")
                .fetch_all(pool)
                .await?
                .into_iter()
                .map(|row| row.get::<String, _>("model_name"))
                .collect::<HashSet<_>>()
        });
        let missing_names: Vec<String> = local_names
            .into_iter()
            .filter(|name| !existing_global.contains(name))
            .collect();
        if missing_names.is_empty() {
            return Ok(0);
        }

        let catalog_rows: Vec<CatalogModel> = with_pool!(self, pool, {
            sqlx::query("SELECT data_json FROM cloud_model_catalog WHERE present=TRUE")
                .fetch_all(pool)
                .await?
                .into_iter()
                .map(|row| {
                    serde_json::from_str::<CatalogModel>(&row.get::<String, _>("data_json"))
                        .map_err(|e| DbError::new(e.to_string()))
                })
                .collect::<Result<Vec<_>, _>>()?
        });
        if catalog_rows.is_empty() {
            return Ok(0);
        }

        let matcher = CatalogMatcher::new(&catalog_rows);
        let matched: Vec<CatalogModel> = missing_names
            .iter()
            .filter_map(|name| matcher.synthesize_for(name))
            .collect();
        if matched.is_empty() {
            return Ok(0);
        }

        with_pool!(self, pool, {
            let mut tx = pool.begin().await?;
            let mut inserted = 0_usize;
            for m in &matched {
                let Some(card) = &m.price_data else {
                    continue;
                };
                let already_exists = sqlx::query(
                    "SELECT 1 FROM model_prices WHERE provider_id IS NULL AND model_name=$1 LIMIT 1",
                )
                .bind(&m.model_name)
                .fetch_optional(&mut *tx)
                .await?
                .is_some();
                if already_exists {
                    continue;
                }
                let data = serde_json::to_string(m).map_err(|e| DbError::new(e.to_string()))?;
                sqlx::query("INSERT INTO cloud_model_catalog(model_name,data_json,source_version,present) VALUES($1,$2,$3,TRUE) ON CONFLICT(model_name) DO UPDATE SET data_json=excluded.data_json,source_version=excluded.source_version,present=TRUE")
                    .bind(&m.model_name)
                    .bind(data)
                    .bind(&m.source_version)
                    .execute(&mut *tx)
                    .await?;
                let rows = sqlx::query("INSERT INTO model_prices(provider_id,model_name,price_data_json,active,created_at_ms,updated_at_ms,source,source_version) VALUES(NULL,$1,$2,TRUE,$3,$3,'cloud',$4) ON CONFLICT DO NOTHING")
                    .bind(&m.model_name)
                    .bind(card.to_string())
                    .bind(now_ms)
                    .bind(&m.source_version)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
                if rows == 1 {
                    inserted += 1;
                    sqlx::query("DELETE FROM price_sync_missing WHERE model_name=$1")
                        .bind(&m.model_name)
                        .execute(&mut *tx)
                        .await?;
                }
            }
            if inserted > 0 {
                sqlx::query("UPDATE price_sync_control SET catalog_generation=catalog_generation+1 WHERE id=1 AND lease_until_ms <= $1")
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
            if inserted > 0 {
                super::bump_stats_generation();
            }
            crate::util::trim_allocator_memory();
            Ok(inserted)
        })
    }

    pub async fn prepare_sync(&self, job: &mut Job) -> Result<(), DbError> {
        job.catalog_generation = self.sync_status().await?["catalog_generation"]
            .as_i64()
            .ok_or_else(|| DbError::new("invalid catalog generation"))?;
        let local_names = self.local_inventory_model_names().await?;
        if !local_names.is_empty() {
            let mut priced_names: HashSet<String> = job
                .models
                .iter()
                .filter(|m| m.price_data.is_some())
                .map(|m| m.model_name.clone())
                .collect();
            let unpriced_positions: std::collections::HashMap<String, usize> = job
                .models
                .iter()
                .enumerate()
                .filter(|(_, m)| m.price_data.is_none())
                .map(|(i, m)| (m.model_name.clone(), i))
                .collect();
            let synthesized: Vec<(Option<usize>, CatalogModel)> = {
                let matcher = CatalogMatcher::new(&job.models);
                let mut items = Vec::new();
                for local_name in local_names {
                    if priced_names.contains(&local_name) {
                        continue;
                    }
                    if let Some(matched) = matcher.synthesize_for(&local_name) {
                        priced_names.insert(local_name.clone());
                        items.push((unpriced_positions.get(&local_name).copied(), matched));
                    }
                }
                items
            };
            for (replace_idx, matched) in synthesized {
                if let Some(idx) = replace_idx {
                    job.models[idx] = matched;
                    job.counts.failed = job.counts.failed.saturating_sub(1);
                } else {
                    job.models.push(matched);
                }
            }
        }
        let prices = self.list_latest_model_prices().await?;
        let sources = self.price_sources().await?;
        let prices: BTreeMap<_, _> = prices
            .iter()
            .filter(|p| p.provider_id.is_none())
            .map(|p| (p.model_name.as_str(), p))
            .collect();
        for m in &job.models {
            if let Some(p) = prices.get(m.model_name.as_str()) {
                job.expected.insert(m.model_name.clone(), p.id);
            }
            let Some(card) = &m.price_data else { continue };
            match prices.get(m.model_name.as_str()) {
                Some(p)
                    if sources
                        .get(&p.id)
                        .ok_or_else(|| DbError::new("local prices changed during preview"))?
                        .source
                        .as_ref()
                        == "manual" =>
                {
                    job.counts.manual_preserved += 1;
                    job.conflicts.push(Conflict {
                        model_name: m.model_name.clone(),
                        local_id: p.id,
                        local_price: p.price.to_json(),
                        cloud_price: card.clone(),
                    });
                }
                Some(p) if p.price.to_json() == *card => job.counts.unchanged += 1,
                Some(_) => job.counts.updated += 1,
                None => job.counts.added += 1,
            }
        }
        Ok(())
    }
    pub async fn apply_sync(
        &self,
        job: &Job,
        selected: &HashSet<String>,
        owner: &str,
    ) -> Result<Counts, DbError> {
        let now = crate::util::now_ms();
        let result: Result<Counts, DbError> = with_pool!(self, pool, {
            let mut tx = pool.begin().await?;
            // Fence the lease for the entire transaction, including a recovered worker.
            if sqlx::query("UPDATE price_sync_control SET lease_until_ms=$1 WHERE id=1 AND owner=$2 AND lease_until_ms>$3").bind(now+300_000).bind(owner).bind(now).execute(&mut *tx).await?.rows_affected()!=1 {return Err(DbError::new("sync lease expired"));}
            let control =
                sqlx::query("SELECT catalog_generation FROM price_sync_control WHERE id=1")
                    .fetch_one(&mut *tx)
                    .await?;
            if control.get::<i64, _>("catalog_generation") != job.catalog_generation {
                return Err(DbError::new(
                    "catalog changed since preview; create a new preview",
                ));
            }
            let mut counts = Counts {
                failed: job.counts.failed,
                ..Counts::default()
            };
            sqlx::query("UPDATE cloud_model_catalog SET present=FALSE")
                .execute(&mut *tx)
                .await?;
            for m in &job.models {
                let data = serde_json::to_string(m).map_err(|e| DbError::new(e.to_string()))?;
                sqlx::query("INSERT INTO cloud_model_catalog(model_name,data_json,source_version,present) VALUES($1,$2,$3,TRUE) ON CONFLICT(model_name) DO UPDATE SET data_json=excluded.data_json,source_version=excluded.source_version,present=TRUE").bind(&m.model_name).bind(data).bind(&job.source_version).execute(&mut *tx).await?;
                let Some(card) = &m.price_data else { continue };
                let current=sqlx::query("SELECT id,source,price_data_json FROM model_prices WHERE provider_id IS NULL AND model_name=$1 AND active=TRUE").bind(&m.model_name).fetch_optional(&mut *tx).await?;
                let current_id = current.as_ref().map(|r| r.get::<i64, _>("id"));
                if current_id != job.expected.get(&m.model_name).copied() {
                    return Err(DbError::new(format!(
                        "price changed since preview: {}",
                        m.model_name
                    )));
                }
                if let Some(r) = current.as_ref() {
                    if r.get::<String, _>("source") == "manual" && !selected.contains(&m.model_name)
                    {
                        counts.manual_preserved += 1;
                        continue;
                    }
                    let old =
                        super::parse_model_price_data(&r.get::<String, _>("price_data_json"))?;
                    if old.to_json() == *card && r.get::<String, _>("source") == "cloud" {
                        counts.unchanged += 1;
                        continue;
                    }
                    let changed=sqlx::query("UPDATE model_prices SET active=FALSE,updated_at_ms=$1 WHERE id=$2 AND active=TRUE").bind(now).bind(current_id).execute(&mut *tx).await?.rows_affected();
                    if changed != 1 {
                        return Err(DbError::new("price changed during apply"));
                    }
                    counts.updated += 1;
                } else {
                    counts.added += 1;
                }
                sqlx::query("INSERT INTO model_prices(provider_id,model_name,price_data_json,active,created_at_ms,updated_at_ms,source,source_version) VALUES(NULL,$1,$2,TRUE,$3,$3,'cloud',$4)").bind(&m.model_name).bind(card.to_string()).bind(now).bind(&job.source_version).execute(&mut *tx).await?;
            }
            sqlx::query("DELETE FROM price_sync_missing")
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO price_sync_missing(model_name,source_version) SELECT DISTINCT pm.upstream_model,$1 FROM provider_models pm WHERE NOT EXISTS (SELECT 1 FROM model_prices p WHERE p.active=TRUE AND p.model_name=pm.upstream_model AND (p.provider_id IS NULL OR p.provider_id=pm.provider_id))").bind(&job.source_version).execute(&mut *tx).await?;
            sqlx::query(
                "UPDATE price_sync_control SET last_success_ms=$1,catalog_version=$2,catalog_generation=catalog_generation+1 WHERE id=1",
            )
            .bind(now)
            .bind(&job.source_version)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(counts)
        });
        let counts = result?;
        super::bump_stats_generation();
        if let Database::Sqlite(sqlite_pool) = self {
            let _ = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE);")
                .execute(sqlite_pool)
                .await;
        }
        Ok(counts)
    }
}
