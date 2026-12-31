use super::*;
use crate::db::upstream_config::{
    RoutePolicy, RoutePolicySaveOutcome, RouteTarget, is_valid_wildcard_model_name,
    normalize_target_upstream_model,
};

pub(super) async fn log_endpoints(state: SharedState) -> HttpResponse {
    let snapshot = match state
        .caches
        .upstream
        .get(&state.db, &state.config.master_key)
        .await
    {
        Ok(snapshot) => snapshot,
        Err(error) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error),
    };
    // Log filters need identities, not connection secrets or one detail request per upstream.
    // Include disabled endpoints so historical requests remain searchable.
    let mut endpoints = Vec::new();
    for provider in &snapshot.providers {
        if let Some(items) = snapshot.endpoints_by_provider.get(&provider.id) {
            for endpoint in items {
                endpoints.push(serde_json::json!({
                    "id": endpoint.id,
                    "provider_id": provider.id,
                    "name": endpoint.name,
                    "provider_name": provider.name,
                }));
            }
        }
    }
    endpoints.sort_by_key(|endpoint| endpoint["id"].as_i64());
    http::json(StatusCode::OK, &endpoints)
}

pub(super) async fn read(state: SharedState, id: Option<i64>, runtime_only: bool) -> HttpResponse {
    let snap = match state
        .caches
        .upstream
        .get(&state.db, &state.config.master_key)
        .await
    {
        Ok(s) => s,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let sync = match state.db.model_sync_states().await {
        Ok(s) => s,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let now = util::now_ms();
    let counts = state.affinity.binding_counts_by_provider(now);
    let usage_by_provider = if runtime_only {
        HashMap::new()
    } else {
        provider_usage_totals(&state).await
    };
    let mut out = Vec::new();
    for p in snap
        .providers
        .iter()
        .filter(|p| id.is_none_or(|id| p.id == id))
    {
        let endpoints = snap
            .endpoints_by_provider
            .get(&p.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let keys = snap
            .keys_by_provider
            .get(&p.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let health = summarize_provider_health(
            endpoints,
            keys,
            &state.endpoint_health,
            &state.upstream_key_health,
            now,
        );
        let runtime_snap = state.provider_runtime.snapshot(p, now);
        let mut provider = provider_to_json(
            p,
            &[],
            health,
            runtime_snap.clone(),
            counts.get(&p.id).copied().unwrap_or_default(),
        );
        for field in ["priority", "weight", "groups"] {
            provider.as_object_mut().map(|v| v.remove(field));
        }
        provider["request_timeout_ms"] = serde_json::json!(p.request_timeout_ms);
        provider["endpoint_failover"] = serde_json::json!(p.endpoint_failover);
        provider["proxy_url"] =
            serde_json::json!(p.proxy_url.as_deref().map(crate::upstream::mask_proxy_url));
        provider["cost_multiplier"] =
            serde_json::json!(p.cost_multiplier.map(|d| d.normalize().to_string()));
        provider["health_summary"] = serde_json::json!({
            "state": runtime_snap.state,
            "available": runtime_snap.available,
            "latency_ewma_ms": runtime_snap.latency_ewma_ms,
            "open_until_ms": runtime_snap.open_until_ms,
            "consecutive_failures": runtime_snap.consecutive_failures,
            "failure_count": runtime_snap.failure_count,
            "success_count": runtime_snap.success_count,
            "last_status": runtime_snap.last_status,
        });
        provider["max_retries"] = serde_json::json!(p.max_attempts.clamp(1, 3) - 1);
        provider["routing_availability"] =
            serde_json::json!(crate::routing_availability::provider(&state, &snap, p));
        provider["endpoint_count"] = serde_json::json!(endpoints.len());
        provider["key_count"] = serde_json::json!(keys.len());
        provider["model_count"] = serde_json::json!(
            snap.provider_models_by_provider
                .get(&p.id)
                .map_or(0, HashMap::len)
        );
        provider["model_sync"] = sync.get(&p.id).cloned().unwrap_or(Value::Null);
        provider["usage"] = provider_usage_value(&usage_by_provider, p.id);
        let mut value = serde_json::json!({"provider":provider,"endpoints":[],"keys":[]});
        if id.is_some() {
            let accounts = match state
                .db
                .list_codex_oauth_account_views(&state.config.master_key, p.id)
                .await
            {
                Ok(a) => a,
                Err(e) => {
                    return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
                }
            };
            let usage_by_key = if runtime_only {
                HashMap::new()
            } else {
                upstream_key_usage_totals(&state, p.id).await
            };
            let is_codex_oauth = p.provider_type == crate::codex_oauth::PROVIDER_TYPE;
            value["endpoints"] = serde_json::json!(
                endpoints
                    .iter()
                    .map(|e| endpoint_to_json(e, state.endpoint_health.snapshot(e.id, now)))
                    .collect::<Vec<_>>()
            );
            value["keys"] = serde_json::json!(
                keys.iter()
                    .map(|k| {
                        let meta = crate::types::UpstreamKeyMeta {
                            id: k.id,
                            provider_id: k.provider_id,
                            name: k.name.clone(),
                            enabled: k.enabled,
                            priority: k.priority,
                            weight: k.weight,
                        };
                        let secret_masked =
                            (!is_codex_oauth).then(|| mask_upstream_secret(&k.secret));
                        let mut v = upstream_key_to_json(
                            &meta,
                            state.upstream_key_health.snapshot(k.id, now),
                            state.quota.snapshot(k.id, now),
                            is_codex_oauth,
                            accounts.get(&k.id),
                            secret_masked.as_deref(),
                            usage_by_key.get(&k.id),
                        );
                        v["configured"] = Value::Bool(true);
                        v["routing_availability"] = serde_json::json!(
                            crate::routing_availability::account(&state, &snap, p, k, None, false)
                        );
                        v
                    })
                    .collect::<Vec<_>>()
            );
        }
        if runtime_only {
            return http::json(
                StatusCode::OK,
                &serde_json::json!({"provider":{
                    "id":p.id,"name":p.name,"enabled":p.enabled,
                    "runtime":value["provider"]["runtime"],
                    "health":value["provider"]["health"],
                    "affinity_sessions":value["provider"]["affinity_sessions"],
                    "routing_availability":value["provider"]["routing_availability"]
                },"endpoints":value["endpoints"],"keys":value["keys"],"recent_errors":state.provider_runtime.recent_errors(p.id)}),
            );
        }
        // The connection resource carries persisted configuration and a short availability summary.
        // Detailed counters, circuit diagnostics and error text belong to /runtime.
        if let Some(provider) = value["provider"].as_object_mut() {
            for field in [
                "health",
                "runtime",
                "affinity_sessions",
                "max_attempts",
                "circuit_breaker_enabled",
                "circuit_breaker_failure_threshold",
                "circuit_breaker_open_ms",
                "circuit_breaker_half_open_success_threshold",
            ] {
                provider.remove(field);
            }
        }
        for name in ["endpoints", "keys"] {
            if let Some(items) = value[name].as_array_mut() {
                for item in items {
                    if let Some(health) = item["health"].as_object_mut() {
                        health.retain(|name, _| {
                            matches!(
                                name.as_str(),
                                "available" | "state" | "open_until_ms" | "last_status"
                            )
                        });
                    }
                    if name == "endpoints" {
                        item.as_object_mut().map(|item| item.remove("weight"));
                    }
                }
            }
        }
        out.push(value);
    }
    if id.is_some() {
        return out.first().map_or_else(
            || http::json_error(StatusCode::NOT_FOUND, "upstream not found"),
            |v| http::json(StatusCode::OK, v),
        );
    }
    http::json(StatusCode::OK, &out)
}

pub(super) async fn routes(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    if req.method() == Method::GET {
        return match state.db.route_policies().await {
            Ok(p) => {
                let mut p = p.into_values().collect::<Vec<_>>();
                p.sort_by(|a, b| a.model_name.cmp(&b.model_name));
                http::json(StatusCode::OK, &p)
            }
            Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
    }
    if req.method() == Method::DELETE {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Reset {
            model_name: String,
        }
        let (_, body, _) =
            match http::read_json_limited::<Reset>(req, state.config.max_request_bytes).await {
                Ok(v) => v,
                Err(e) => return *e,
            };
        let model_name = body.model_name.trim();
        if model_name.is_empty() || model_name == "*" {
            return http::json_error(StatusCode::BAD_REQUEST, "default route cannot be removed");
        }
        return match state.db.delete_route_policy(model_name).await {
            Ok(()) => {
                state.caches.upstream.invalidate();
                state.affinity.clear();
                http::json(StatusCode::OK, &serde_json::json!({"ok":true}))
            }
            Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
    }
    fn default_enabled() -> bool {
        true
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SaveRoutePolicyReq {
        #[serde(default)]
        previous_model_name: Option<String>,
        #[serde(default)]
        create_only: bool,
        model_name: String,
        #[serde(default = "default_enabled")]
        enabled: bool,
        mode: String,
        sticky: bool,
        failover: bool,
        #[serde(default)]
        model_fallback: bool,
        targets: Vec<RouteTarget>,
    }
    let (_, req_body, _) =
        match http::read_json_limited::<SaveRoutePolicyReq>(req, state.config.max_request_bytes)
            .await
        {
            Ok(v) => v,
            Err(e) => return *e,
        };
    let model_name = req_body.model_name.trim().to_string();
    let previous_model_name = req_body
        .previous_model_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    if previous_model_name.as_deref() == Some("*") && model_name != "*" {
        return http::json_error(StatusCode::BAD_REQUEST, "default route cannot be renamed");
    }
    if model_name == "*"
        && (!req_body.enabled
            || req_body.model_fallback
            || req_body.targets.iter().any(|t| {
                t.upstream_model
                    .as_deref()
                    .is_some_and(|v| !v.trim().is_empty())
            }))
    {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid default route policy");
    }
    if model_name != "*" && model_name.contains('*') && !is_valid_wildcard_model_name(&model_name) {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid wildcard model pattern");
    }
    if req_body
        .targets
        .iter()
        .any(|t| t.upstream_model.as_deref().is_some_and(|v| v.contains('*')))
    {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "upstream_model cannot contain wildcard",
        );
    }
    let has_duplicate_target = if model_name == "*" {
        req_body
            .targets
            .iter()
            .map(|t| t.provider_id)
            .collect::<std::collections::HashSet<_>>()
            .len()
            != req_body.targets.len()
    } else {
        req_body
            .targets
            .iter()
            .map(|t| {
                (
                    t.provider_id,
                    t.effective_upstream_model(&model_name).to_string(),
                )
            })
            .collect::<std::collections::HashSet<_>>()
            .len()
            != req_body.targets.len()
    };
    if model_name.is_empty()
        || !matches!(
            req_body.mode.as_str(),
            "ordered" | "weighted" | "round_robin"
        )
        || (model_name != "*" && req_body.targets.is_empty())
        || req_body
            .targets
            .iter()
            .any(|t| t.priority < 0 || t.weight < 1)
        || has_duplicate_target
    {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid model route policy");
    }
    let providers = match state.db.list_upstream_providers().await {
        Ok(p) => p,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    if req_body
        .targets
        .iter()
        .any(|t| !providers.iter().any(|p| p.id == t.provider_id))
    {
        return http::json_error(StatusCode::BAD_REQUEST, "unknown upstream");
    }
    let targets = req_body
        .targets
        .into_iter()
        .map(|target| RouteTarget {
            provider_id: target.provider_id,
            upstream_model: if model_name == "*" {
                None
            } else {
                normalize_target_upstream_model(&model_name, target.upstream_model.as_deref())
            },
            enabled: if model_name == "*" {
                true
            } else {
                target.enabled
            },
            priority: target.priority,
            weight: target.weight,
        })
        .collect();
    let policy = RoutePolicy {
        model_name,
        enabled: req_body.enabled,
        mode: req_body.mode,
        sticky: req_body.sticky,
        failover: req_body.failover,
        model_fallback: req_body.model_fallback,
        targets,
    };
    match state
        .db
        .save_route_policy_atomic(
            &policy,
            previous_model_name.as_deref(),
            req_body.create_only,
        )
        .await
    {
        Ok(RoutePolicySaveOutcome::Saved) => {
            state.caches.upstream.invalidate();
            state.affinity.clear();
            crate::price_sync::reconcile_inventory_prices(&state).await;
            http::json(StatusCode::OK, &policy)
        }
        Ok(RoutePolicySaveOutcome::Conflict) => http::json_error(
            StatusCode::CONFLICT,
            "a routing rule for this model name already exists",
        ),
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
