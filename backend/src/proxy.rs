use std::collections::{BTreeMap, HashSet, VecDeque};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Instant;

use bytes::{Bytes, BytesMut};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Frame, Incoming, SizeHint};
use hyper::header::{
    ACCEPT, AUTHORIZATION, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, HOST, HeaderName, HeaderValue,
    PROXY_AUTHENTICATE, PROXY_AUTHORIZATION, TE, TRAILER, TRANSFER_ENCODING, UPGRADE, USER_AGENT,
};
use hyper::http::HeaderMap;
use hyper::{Method, Request, Response, StatusCode, Uri};
use pin_project_lite::pin_project;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio::time;

use crate::affinity::{AffinityBinding, AffinityIdentity, extract_affinity_identity};
use crate::api_key_usage::{ApiKeyUsagePermit, KeyAdmissionError, settle_api_key_usage};
use crate::cache::upstream_cache::UpstreamSnapshot;
use crate::health::RuntimeHealthAttemptGuard;
use crate::http::{self, HttpResponse};
use crate::messages_via_chat::{
    ChatSseToMessages, chat_response_to_messages, messages_request_to_chat,
};
use crate::messages_via_responses::{
    ResponsesSseToMessages, messages_count_to_responses, messages_request_to_responses,
    parse_reported_usage, reported_event_usage, responses_response_to_messages,
};
use crate::metrics::{FailoverKind, RequestMetric};
use crate::openai::{
    OpenAiRequestInfo, ensure_include_usage, parse_request_info, rewrite_root_string_field,
};
use crate::pricing::{PriceVersion, PricingEvaluation, evaluate_price_with_multiplier};
use crate::provider_runtime::{BreakerTransition, ProviderAttemptGuard, ProviderCapacityPermit};
use crate::request_overrides::RequestOverrideContext;
use crate::responses_via_chat::{
    ChatSseToResponses, ConversionContext, chat_response_to_responses, has_previous_response_id,
    responses_request_to_chat,
};
use crate::selector;
use crate::state::SharedState;
use crate::telemetry::TelemetryEvent;
use crate::types::{ApiFormat, ApiKeyAuth, UpstreamKey, UpstreamProvider, Usage};
use crate::upstream_url;
use crate::util;

const CODEX_NON_STREAM_MAX_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProxyOperation {
    Generate,
    CountTokens,
}

fn anthropic_error_type(status: StatusCode) -> &'static str {
    match status.as_u16() {
        400 => "invalid_request_error",
        401 => "authentication_error",
        403 => "permission_error",
        404 => "not_found_error",
        413 => "request_too_large",
        429 => "rate_limit_error",
        500 => "api_error",
        503 => "overloaded_error",
        504 => "timeout_error",
        _ => "api_error",
    }
}

fn proxy_error(
    api_format: ApiFormat,
    status: StatusCode,
    message: impl Into<String>,
) -> HttpResponse {
    match api_format {
        ApiFormat::AnthropicMessages => {
            http::anthropic_error(status, anthropic_error_type(status), message)
        }
        ApiFormat::Gemini => http::gemini_error(status, message),
        _ => http::json_error(status, message),
    }
}

pub(crate) fn key_admission_response(
    api_format: ApiFormat,
    error: KeyAdmissionError,
) -> HttpResponse {
    let mut resp = if !matches!(api_format, ApiFormat::AnthropicMessages | ApiFormat::Gemini)
        && matches!(
            error,
            KeyAdmissionError::Exhausted
                | KeyAdmissionError::WindowLimitReached(_)
                | KeyAdmissionError::RpmLimited { .. }
                | KeyAdmissionError::ConcurrencyLimited
        ) {
        let error_type = match error {
            KeyAdmissionError::RpmLimited { .. } | KeyAdmissionError::ConcurrencyLimited => {
                "rate_limit_error"
            }
            _ => "insufficient_quota",
        };
        http::json(
            error.status(),
            &serde_json::json!({
                "error": {"type": error_type, "code": error.code(), "message": error.message()}
            }),
        )
    } else {
        proxy_error(api_format, error.status(), error.message())
    };
    if let Some(secs) = error.retry_after_secs()
        && let Ok(val) = HeaderValue::from_str(&secs.to_string())
    {
        resp.headers_mut().insert(hyper::header::RETRY_AFTER, val);
    }
    resp
}

pub async fn handle(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    if let Some(gemini_route) = crate::gemini::parse_route(req.method(), path) {
        return match gemini_route {
            crate::gemini::GeminiRoute::ListModels => list_gemini_models(req, state).await,
            crate::gemini::GeminiRoute::GetModel { model } => {
                get_gemini_model(req, state, model).await
            }
            crate::gemini::GeminiRoute::GenerateContent { model, stream } => {
                proxy_request(
                    ApiFormat::Gemini,
                    ProxyOperation::Generate,
                    Some(model),
                    stream,
                    req,
                    state,
                )
                .await
            }
            crate::gemini::GeminiRoute::CountTokens { model } => {
                proxy_request(
                    ApiFormat::Gemini,
                    ProxyOperation::CountTokens,
                    Some(model),
                    false,
                    req,
                    state,
                )
                .await
            }
        };
    }
    match (req.method(), path) {
        (&Method::GET, "/v1/models") => list_models(req, state).await,
        (&Method::GET, "/v1/faro/bootstrap") => faro_bootstrap(req, state).await,
        (&Method::GET, "/v1/responses") if hyper_tungstenite::is_upgrade_request(&req) => {
            crate::responses_ws::handle(req, state).await
        }
        (&Method::GET, "/v1/responses") => responses_websocket_upgrade_required(),
        (&Method::POST, "/v1/messages") => {
            proxy_openai(
                ApiFormat::AnthropicMessages,
                ProxyOperation::Generate,
                req,
                state,
            )
            .await
        }
        (&Method::POST, "/v1/messages/count_tokens") => {
            proxy_openai(
                ApiFormat::AnthropicMessages,
                ProxyOperation::CountTokens,
                req,
                state,
            )
            .await
        }
        (&Method::POST, "/v1/chat/completions") => {
            proxy_openai(
                ApiFormat::ChatCompletions,
                ProxyOperation::Generate,
                req,
                state,
            )
            .await
        }
        (&Method::POST, "/v1/responses") => {
            proxy_openai(ApiFormat::Responses, ProxyOperation::Generate, req, state).await
        }
        _ => {
            if path.starts_with("/v1beta/") {
                http::gemini_error(StatusCode::NOT_FOUND, "not found")
            } else {
                http::json_error(StatusCode::NOT_FOUND, "not found")
            }
        }
    }
}

fn responses_websocket_upgrade_required() -> HttpResponse {
    let mut response = http::json_error(
        StatusCode::UPGRADE_REQUIRED,
        "websocket upgrade headers are missing; reverse proxies must forward Upgrade and Connection",
    );
    response
        .headers_mut()
        .insert(UPGRADE, HeaderValue::from_static("websocket"));
    response
}

fn is_anthropic_models_client(headers: &HeaderMap) -> bool {
    headers.contains_key("anthropic-version")
        || (headers.contains_key("x-api-key") && !headers.contains_key(AUTHORIZATION))
        || headers
            .get(USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ua| {
                let lower = ua.to_ascii_lowercase();
                lower.contains("claude-cli") || lower.contains("claude-code")
            })
}

fn model_supports_format_for_key(
    snap: &UpstreamSnapshot,
    api_key: &ApiKeyAuth,
    model: &str,
    format: ApiFormat,
) -> bool {
    collect_provider_routes(snap, format, model, true).is_ok_and(|(routes, _)| {
        routes.iter().any(|r| {
            r.provider.enabled
                && api_key.allowed_provider_ids.contains(&r.provider.id)
                && snap
                    .keys_by_provider
                    .get(&r.provider.id)
                    .is_some_and(|keys| {
                        keys.iter()
                            .any(|k| k.enabled && key_allows_model(snap, k.id, &r.upstream_model))
                    })
        })
    })
}

async fn faro_bootstrap(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let now_ms = util::now_ms();
    let Some(api_key_plaintext) = http::api_key_token(&req) else {
        return http::json_error(StatusCode::UNAUTHORIZED, "missing bearer token");
    };
    let auth = match state
        .caches
        .api_keys
        .validate(
            &state.db,
            &state.config.master_key,
            api_key_plaintext,
            now_ms,
        )
        .await
    {
        Ok(v) => v,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let Some(api_key) = auth else {
        return http::json_error(StatusCode::UNAUTHORIZED, "invalid api key");
    };
    let _key_usage_permit = match state.api_key_usage.admit(&state.db, &api_key).await {
        Ok(permit) => permit,
        Err(error) => return key_admission_response(ApiFormat::Responses, error),
    };
    let snap = match state
        .caches
        .upstream
        .get(&state.db, &state.config.master_key)
        .await
    {
        Ok(items) => items,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };

    const ALL_FORMATS: &[(ApiFormat, &str)] = &[
        (ApiFormat::ChatCompletions, "chat_completions"),
        (ApiFormat::Responses, "responses"),
        (ApiFormat::AnthropicMessages, "messages"),
        (ApiFormat::Gemini, "gemini"),
    ];
    let mut models = Vec::new();
    for model_id in &snap.model_registry_ids {
        let protocols = ALL_FORMATS
            .iter()
            .filter_map(|(fmt, label)| {
                model_supports_format_for_key(&snap, &api_key, model_id, *fmt).then_some(*label)
            })
            .collect::<Vec<_>>();
        if protocols.is_empty() {
            continue;
        }
        let is_route_rule = snap
            .route_policies
            .get(model_id)
            .is_some_and(|policy| policy.enabled && policy.model_name != "*");
        models.push(serde_json::json!({
            "id": model_id,
            "protocols": protocols,
            "is_route_rule": is_route_rule,
        }));
    }

    let version = option_env!("FARO_VERSION")
        .or(option_env!("LITTLE_GATE_VERSION"))
        .unwrap_or(concat!("v", env!("CARGO_PKG_VERSION")));
    let mut response = http::json(
        StatusCode::OK,
        &serde_json::json!({
            "server_version": version,
            "key": {
                "id": api_key.id,
                "name": api_key.name,
                "expires_at_ms": api_key.expires_at_ms,
                "usage_limit": api_key.usage_limit,
                "allowed_provider_count": api_key.allowed_provider_ids.len(),
            },
            "endpoints": {
                "openai": "/v1",
                "anthropic": "",
                "gemini": "/v1beta",
            },
            "models": models,
        }),
    );
    response.headers_mut().insert(
        hyper::header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

async fn list_models(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    if crate::gemini::is_gemini_client_request(&req) {
        return list_gemini_models(req, state).await;
    }
    let now_ms = util::now_ms();

    let Some(api_key_plaintext) = http::api_key_token(&req) else {
        return http::json_error(StatusCode::UNAUTHORIZED, "missing bearer token");
    };
    let anthropic_client = is_anthropic_models_client(req.headers());

    let auth = match state
        .caches
        .api_keys
        .validate(
            &state.db,
            &state.config.master_key,
            api_key_plaintext,
            now_ms,
        )
        .await
    {
        Ok(v) => v,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let Some(api_key) = auth else {
        return http::json_error(StatusCode::UNAUTHORIZED, "invalid api key");
    };
    let _key_usage_permit = match state.api_key_usage.admit(&state.db, &api_key).await {
        Ok(permit) => permit,
        Err(error) => {
            let format = if anthropic_client {
                ApiFormat::AnthropicMessages
            } else {
                ApiFormat::Responses
            };
            return key_admission_response(format, error);
        }
    };
    let snap = match state
        .caches
        .upstream
        .get(&state.db, &state.config.master_key)
        .await
    {
        Ok(items) => items,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };

    if let Some(version) = crate::codex_catalog::client_version(req.uri()) {
        let candidates = codex_catalog_candidates(&snap, &api_key.allowed_provider_ids, now_ms);
        let catalog = match crate::codex_catalog::build_catalog(candidates, &version) {
            Ok(catalog) => catalog,
            Err(error) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error),
        };
        if catalog.included < catalog.total {
            log::warn!(
                "Codex model catalog exceeded client byte limit: included {} of {} models",
                catalog.included,
                catalog.total
            );
        }
        let mut response = http::empty(StatusCode::OK);
        response.headers_mut().insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        response.headers_mut().insert(
            hyper::header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        *response.body_mut() = http::full(Bytes::from(catalog.body), None);
        return response;
    }

    let formats: &[ApiFormat] = if anthropic_client {
        &[ApiFormat::AnthropicMessages]
    } else {
        &[
            ApiFormat::ChatCompletions,
            ApiFormat::Responses,
            ApiFormat::AnthropicMessages,
            ApiFormat::Gemini,
        ]
    };
    let data = snap
        .model_registry_ids
        .iter()
        .filter(|model| {
            formats
                .iter()
                .copied()
                .any(|format| model_supports_format_for_key(&snap, &api_key, model, format))
        })
        .collect::<Vec<_>>();

    if anthropic_client {
        let data = data
            .iter()
            .map(|id| {
                serde_json::json!({
                    "type": "model",
                    "id": id,
                    "display_name": id,
                    "created_at": "1970-01-01T00:00:00Z",
                })
            })
            .collect::<Vec<_>>();
        return http::json(
            StatusCode::OK,
            &serde_json::json!({
                "data": data,
                "has_more": false,
                "first_id": data.first().and_then(|item| item.get("id")).cloned(),
                "last_id": data.last().and_then(|item| item.get("id")).cloned(),
            }),
        );
    }

    let data = data
        .into_iter()
        .map(|id| {
            serde_json::json!({
                "id": id,
                "object": "model",
                "created": 0,
                "owned_by": "faro"
            })
        })
        .collect::<Vec<_>>();

    http::json(
        StatusCode::OK,
        &serde_json::json!({
            "object": "list",
            "data": data
        }),
    )
}

async fn authenticate_gemini_models(
    req: &Request<Incoming>,
    state: &SharedState,
) -> Result<(ApiKeyAuth, std::sync::Arc<UpstreamSnapshot>), Box<HttpResponse>> {
    let now_ms = util::now_ms();
    let Some(api_key_plaintext) = crate::gemini::api_key_token(req) else {
        return Err(Box::new(http::gemini_error(
            StatusCode::UNAUTHORIZED,
            "missing api key",
        )));
    };
    let auth = state
        .caches
        .api_keys
        .validate(
            &state.db,
            &state.config.master_key,
            &api_key_plaintext,
            now_ms,
        )
        .await
        .map_err(|e| Box::new(http::gemini_error(StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    let Some(api_key) = auth else {
        return Err(Box::new(http::gemini_error(
            StatusCode::UNAUTHORIZED,
            "invalid api key",
        )));
    };
    let _key_usage_permit = match state.api_key_usage.admit(&state.db, &api_key).await {
        Ok(permit) => permit,
        Err(error) => return Err(Box::new(key_admission_response(ApiFormat::Gemini, error))),
    };
    let snap = state
        .caches
        .upstream
        .get(&state.db, &state.config.master_key)
        .await
        .map_err(|e| Box::new(http::gemini_error(StatusCode::INTERNAL_SERVER_ERROR, e)))?;
    Ok((api_key, snap))
}

fn gemini_model_is_routable(snap: &UpstreamSnapshot, api_key: &ApiKeyAuth, model: &str) -> bool {
    collect_provider_routes(snap, ApiFormat::Gemini, model, true).is_ok_and(|(routes, _)| {
        routes.iter().any(|r| {
            r.provider.enabled
                && api_key.allowed_provider_ids.contains(&r.provider.id)
                && snap
                    .keys_by_provider
                    .get(&r.provider.id)
                    .is_some_and(|keys| {
                        keys.iter()
                            .any(|k| k.enabled && key_allows_model(snap, k.id, &r.upstream_model))
                    })
        })
    })
}

async fn list_gemini_models(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let (api_key, snap) = match authenticate_gemini_models(&req, &state).await {
        Ok(v) => v,
        Err(resp) => return *resp,
    };
    let models = snap
        .model_registry_ids
        .iter()
        .filter(|model| gemini_model_is_routable(&snap, &api_key, model))
        .map(|id| crate::gemini::model_entry_json(id))
        .collect::<Vec<_>>();
    http::json(StatusCode::OK, &serde_json::json!({ "models": models }))
}

async fn get_gemini_model(
    req: Request<Incoming>,
    state: SharedState,
    model: String,
) -> HttpResponse {
    let (api_key, snap) = match authenticate_gemini_models(&req, &state).await {
        Ok(v) => v,
        Err(resp) => return *resp,
    };
    let normalized = crate::gemini::normalize_model_id(&model);
    if !gemini_model_is_routable(&snap, &api_key, normalized) {
        return http::gemini_error(
            StatusCode::NOT_FOUND,
            format!("models/{normalized} is not found"),
        );
    }
    http::json(StatusCode::OK, &crate::gemini::model_entry_json(normalized))
}

fn codex_catalog_candidates(
    snap: &UpstreamSnapshot,
    allowed_provider_ids: &[i64],
    now_ms: i64,
) -> Vec<crate::codex_catalog::CatalogCandidate> {
    snap.model_registry_ids
        .iter()
        .filter_map(|model| {
            let (routes, _) =
                collect_provider_routes(snap, ApiFormat::Responses, model, true).ok()?;
            let routes: Vec<_> = routes
                .into_iter()
                .filter(|route| {
                    route.provider.enabled
                        && allowed_provider_ids.contains(&route.provider.id)
                        && snap
                            .endpoints_by_provider
                            .get(&route.provider.id)
                            .is_some_and(|items| items.iter().any(|endpoint| endpoint.enabled))
                        && snap
                            .keys_by_provider
                            .get(&route.provider.id)
                            .is_some_and(|keys| {
                                keys.iter().any(|key| {
                                    key.enabled
                                        && snap.key_allows_model(key.id, &route.upstream_model)
                                        && (route.provider.provider_type
                                            != crate::codex_oauth::PROVIDER_TYPE
                                            || snap
                                                .codex_oauth_by_key
                                                .get(&key.id)
                                                .is_some_and(|account| {
                                                    account.is_routable(
                                                        now_ms,
                                                        crate::codex_oauth::DEFAULT_QUOTA_BLOCK_CAP_MS,
                                                    )
                                                }))
                                })
                            })
                })
                .collect();
            let first = routes.first()?;
            let metadata_model = routes
                .iter()
                .all(|route| {
                    route.protocol.conversion.is_none()
                        && route.upstream_model == first.upstream_model
                })
                .then(|| first.upstream_model.clone());
            Some(crate::codex_catalog::CatalogCandidate {
                slug: model.clone(),
                metadata_model,
            })
        })
        .collect()
}

async fn proxy_openai(
    api_format: ApiFormat,
    operation: ProxyOperation,
    req: Request<Incoming>,
    state: SharedState,
) -> HttpResponse {
    proxy_request(api_format, operation, None, false, req, state).await
}

async fn proxy_request(
    api_format: ApiFormat,
    operation: ProxyOperation,
    path_model: Option<String>,
    gemini_stream: bool,
    req: Request<Incoming>,
    state: SharedState,
) -> HttpResponse {
    let start = Instant::now();
    let _inflight = state.metrics.inflight_guard();
    let now_ms = util::now_ms();

    let record_request_metric = |http_status: Option<i32>, error_type: Option<&str>| {
        if operation == ProxyOperation::CountTokens {
            return;
        }
        state.metrics.record_request(
            api_format,
            RequestMetric {
                http_status,
                error_type,
                duration_ms: Some(start.elapsed().as_millis() as i64),
                usage: Usage::default(),
                pricing: PricingEvaluation::usage_missing(),
            },
        );
    };

    let api_key_owned = if api_format == ApiFormat::Gemini {
        crate::gemini::api_key_token(&req)
    } else {
        http::api_key_token(&req).map(str::to_string)
    };
    let Some(api_key_plaintext) = api_key_owned.as_deref() else {
        record_request_metric(
            Some(StatusCode::UNAUTHORIZED.as_u16() as i32),
            Some("missing_bearer_token"),
        );
        return proxy_error(api_format, StatusCode::UNAUTHORIZED, "missing bearer token");
    };

    let auth = match state
        .caches
        .api_keys
        .validate(
            &state.db,
            &state.config.master_key,
            api_key_plaintext,
            now_ms,
        )
        .await
    {
        Ok(v) => v,
        Err(e) => {
            record_request_metric(
                Some(StatusCode::INTERNAL_SERVER_ERROR.as_u16() as i32),
                Some("api_key_validate_failed"),
            );
            return proxy_error(api_format, StatusCode::INTERNAL_SERVER_ERROR, e);
        }
    };

    let Some(api_key) = auth else {
        record_request_metric(
            Some(StatusCode::UNAUTHORIZED.as_u16() as i32),
            Some("invalid_api_key"),
        );
        return proxy_error(api_format, StatusCode::UNAUTHORIZED, "invalid api key");
    };
    let routing_trace = std::sync::Arc::new(parking_lot::Mutex::new(RoutingTrace {
        attempt_limit: crate::resilience::MAX_ATTEMPTS,
        authorized_provider_ids: api_key.allowed_provider_ids.clone(),
        authorized_groups: api_key
            .provider_groups
            .iter()
            .map(|group| serde_json::json!({ "id": group.id, "name": group.name }))
            .collect(),
        ..RoutingTrace::default()
    }));

    let mut telemetry_permit = match state.telemetry.try_reserve_permit() {
        Ok(p) => Some(p),
        Err(_) => {
            state.metrics.record_telemetry_dropped();
            None
        }
    };

    fn submit_with_permit(
        permit: &mut Option<mpsc::OwnedPermit<TelemetryEvent>>,
        event: TelemetryEvent,
    ) {
        let Some(permit) = permit.take() else {
            return;
        };
        let _ = permit.send(event);
    }

    let request_efforts = parking_lot::Mutex::new((None::<String>, None::<String>));
    let request_tiers = parking_lot::Mutex::new((None::<String>, None::<String>, None::<String>));
    let submit = |permit: &mut Option<mpsc::OwnedPermit<TelemetryEvent>>,
                  status: StatusCode,
                  error: Option<(&'static str, String)>,
                  provider_id: Option<i64>,
                  endpoint_id: Option<i64>,
                  upstream_key_id: Option<i64>,
                  upstream_api_format: Option<&'static str>,
                  model: Option<String>| {
        let (error_type, error_message) = error
            .map(|(kind, message)| (Some(kind.to_owned()), Some(message)))
            .unwrap_or_default();
        if error_type.is_some() {
            routing_trace.lock().terminal = Some(serde_json::json!({
                "status": status.as_u16(),
                "error_type": error_type,
                "message": error_message,
            }));
        }
        let (requested_service_tier, upstream_service_tier, service_tier) =
            request_tiers.lock().clone();
        let (requested_reasoning_effort, upstream_reasoning_effort) =
            request_efforts.lock().clone();
        submit_with_permit(
            permit,
            TelemetryEvent {
                id: None,
                api_key_id: api_key.id,
                log_enabled: api_key.log_enabled,
                provider_id,
                endpoint_id,
                upstream_key_id,
                api_format: api_format_name(api_format),
                upstream_api_format,
                model,
                http_status: Some(status.as_u16() as i32),
                error_type,
                error_message,
                t_stream_ms: None,
                t_first_byte_ms: None,
                t_first_token_ms: None,
                duration_ms: Some(start.elapsed().as_millis() as i64),
                usage: Usage::default(),
                usage_observed: false,
                price_version_id: None,
                price_tier_index: None,
                time_ms: util::now_ms(),
                span_kind: match operation {
                    ProxyOperation::Generate => "request",
                    ProxyOperation::CountTokens => "count_tokens",
                },
                transport: "http",
                parent_id: None,
                ws_session_id: None,
                ttft_source: None,
                requested_reasoning_effort,
                upstream_reasoning_effort,
                requested_service_tier,
                upstream_service_tier,
                service_tier,
                routing_trace: Some(routing_trace_value(&routing_trace)),
            },
        );
    };
    let submit_err = |permit: &mut Option<mpsc::OwnedPermit<TelemetryEvent>>,
                      status: StatusCode,
                      error_type: &'static str,
                      error_message: String,
                      provider_id: Option<i64>,
                      endpoint_id: Option<i64>,
                      upstream_key_id: Option<i64>,
                      model: Option<String>| {
        submit(
            permit,
            status,
            Some((error_type, error_message)),
            provider_id,
            endpoint_id,
            upstream_key_id,
            None,
            model,
        );
    };

    let (parts, body_bytes) =
        match http::read_body_limited(req, state.config.max_request_bytes).await {
            Ok(v) => v,
            Err(_resp) => {
                submit_err(
                    &mut telemetry_permit,
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "request_too_large",
                    "request body too large".to_string(),
                    None,
                    None,
                    None,
                    None,
                );
                record_request_metric(
                    Some(StatusCode::PAYLOAD_TOO_LARGE.as_u16() as i32),
                    Some("request_too_large"),
                );
                return proxy_error(
                    api_format,
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "request body too large",
                );
            }
        };

    {
        let (req_effort, req_tier) =
            crate::response_events::extract_request_telemetry_fields(&body_bytes);
        request_efforts.lock().0 = req_effort;
        request_tiers.lock().0 = req_tier;
    }
    let info = parse_request_info(&body_bytes);
    let Some(model_name) = path_model.or_else(|| info.model.clone()) else {
        submit_err(
            &mut telemetry_permit,
            StatusCode::BAD_REQUEST,
            "missing_model",
            "missing model".to_string(),
            None,
            None,
            None,
            None,
        );
        record_request_metric(
            Some(StatusCode::BAD_REQUEST.as_u16() as i32),
            Some("missing_model"),
        );
        return proxy_error(api_format, StatusCode::BAD_REQUEST, "missing model");
    };
    let key_usage_permit = match state.api_key_usage.admit(&state.db, &api_key).await {
        Ok(permit) => permit,
        Err(error) => {
            record_request_metric(Some(error.status().as_u16() as i32), Some(error.code()));
            return key_admission_response(api_format, error);
        }
    };

    let request_method = parts.method.clone();
    let request_version = parts.version;
    let request_headers = parts.headers.clone();
    let request_path_and_query = parts.uri.path_and_query().cloned();
    let request_override_context = RequestOverrideContext::new();
    let affinity_identity = if operation == ProxyOperation::Generate {
        extract_affinity_identity(&request_headers, &body_bytes, api_key.id)
            .map(|i| i.for_model(&model_name))
    } else {
        None
    };
    let existing_affinity_binding = affinity_identity
        .as_ref()
        .and_then(|identity| state.affinity.lookup(identity, util::now_ms()));
    if affinity_identity.is_some() {
        state
            .metrics
            .record_affinity_lookup(existing_affinity_binding.is_some());
    }

    let api_format_str = api_format_name(api_format);

    let mut plan = match build_upstream_plan(
        &state,
        api_format,
        &model_name,
        &api_key,
        affinity_identity.as_ref(),
        true,
        operation,
    )
    .await
    {
        Ok(v) => v,
        Err(error) => {
            apply_route_diagnostics(&routing_trace, &error.diagnostics);
            submit_err(
                &mut telemetry_permit,
                error.status,
                error.code,
                error.message.clone(),
                None,
                None,
                None,
                Some(model_name.clone()),
            );
            record_request_metric(Some(error.status.as_u16() as i32), Some(error.code));
            return route_resolution_error_response(&error, &model_name, api_format);
        }
    };
    apply_route_diagnostics(&routing_trace, &plan.diagnostics);
    let mut encrypted_recovery = crate::encrypted_content::RequestRecovery::new(
        api_format == ApiFormat::Responses && plan.runtime.encrypted_content_recovery,
        affinity_identity
            .as_ref()
            .map(AffinityIdentity::derived_prompt_cache_key),
    );
    if api_format == ApiFormat::Responses && has_previous_response_id(&body_bytes) {
        let mut rejected_conversion_candidates = HashSet::new();
        plan.attempts.retain(|attempt| {
            if !attempt.protocol.is_responses_via_chat() {
                return true;
            }
            rejected_conversion_candidates
                .insert((attempt.provider.id, attempt.upstream_model.clone()));
            false
        });
        for (provider_id, upstream_model) in rejected_conversion_candidates {
            plan.diagnostics.reject(
                Some(provider_id),
                &upstream_model,
                "protocol",
                "previous_response_id_unsupported",
                "previous_response_id requires a native Responses upstream",
            );
        }
        apply_route_diagnostics(&routing_trace, &plan.diagnostics);
        if plan.attempts.is_empty() {
            let error = RouteResolutionError::new(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "previous_response_id_unsupported",
                "previous_response_id requires a native Responses upstream",
                plan.diagnostics.clone(),
            );
            submit_err(
                &mut telemetry_permit,
                error.status,
                error.code,
                error.message.clone(),
                None,
                None,
                None,
                Some(model_name.clone()),
            );
            record_request_metric(
                Some(StatusCode::BAD_REQUEST.as_u16() as i32),
                Some("previous_response_id_unsupported"),
            );
            return route_resolution_error_response(&error, &model_name, api_format);
        }
    }
    routing_trace.lock().model_route = plan.route_policy.clone();
    if operation == ProxyOperation::CountTokens {
        drop(key_usage_permit);
        if api_format == ApiFormat::Gemini {
            return match count_gemini_tokens(
                &state,
                &parts,
                &body_bytes,
                &plan.attempts,
                &routing_trace,
            )
            .await
            {
                Ok((body, total_tokens, upstream)) => {
                    let upstream_api_format =
                        Some(api_format_name(upstream.protocol.upstream_api_format));
                    routing_trace.lock().terminal = Some(serde_json::json!({
                        "status": 200,
                        "total_tokens": total_tokens,
                        "count_source": "gemini",
                    }));
                    submit(
                        &mut telemetry_permit,
                        StatusCode::OK,
                        None,
                        Some(upstream.provider.id),
                        Some(upstream.endpoint.id),
                        Some(upstream.key.id),
                        upstream_api_format,
                        Some(model_name),
                    );
                    let mut response = http::empty(StatusCode::OK);
                    response.headers_mut().insert(
                        CONTENT_TYPE,
                        HeaderValue::from_static("application/json; charset=utf-8"),
                    );
                    *response.body_mut() = http::full(body, None);
                    response
                }
                Err(failure) => {
                    submit_err(
                        &mut telemetry_permit,
                        failure.status,
                        failure.error_type,
                        failure.error_message.clone(),
                        failure.provider_id,
                        failure.endpoint_id,
                        failure.upstream_key_id,
                        Some(model_name),
                    );
                    proxy_error(api_format, failure.status, failure.error_message)
                }
            };
        }
        return match count_messages_tokens(
            &state,
            &parts,
            &body_bytes,
            &plan.attempts,
            &routing_trace,
        )
        .await
        {
            Ok((input_tokens, upstream)) => {
                let upstream_api_format =
                    upstream.map(|route| api_format_name(route.protocol.upstream_api_format));
                routing_trace.lock().terminal = Some(serde_json::json!({
                    "status": 200,
                    "input_tokens": input_tokens,
                    "count_source": upstream_api_format.unwrap_or("local_estimate"),
                }));
                submit(
                    &mut telemetry_permit,
                    StatusCode::OK,
                    None,
                    upstream.map(|route| route.provider.id),
                    upstream.map(|route| route.endpoint.id),
                    upstream.map(|route| route.key.id),
                    upstream_api_format,
                    Some(model_name),
                );
                http::json(
                    StatusCode::OK,
                    &serde_json::json!({ "input_tokens": input_tokens }),
                )
            }
            Err(failure) => {
                submit_err(
                    &mut telemetry_permit,
                    failure.status,
                    failure.error_type,
                    failure.error_message.clone(),
                    failure.provider_id,
                    failure.endpoint_id,
                    failure.upstream_key_id,
                    Some(model_name),
                );
                proxy_error(api_format, failure.status, failure.error_message)
            }
        };
    }
    let affinity_identity = if plan.sticky { affinity_identity } else { None };
    let affinity_binding = apply_affinity_to_plan(
        &state,
        affinity_identity.as_ref(),
        existing_affinity_binding,
        &mut plan,
    );
    {
        let mut trace = routing_trace.lock();
        trace.affinity = affinity_identity.as_ref().map(|identity| {
            serde_json::json!({
                "source": identity.source,
                "hash": identity.log_hash,
                "hit": existing_affinity_binding.is_some(),
                "bound_provider_id": affinity_binding.map(|binding| binding.provider_id),
                "bound_upstream_key_id": affinity_binding.and_then(|binding| binding.upstream_key_id),
                "bound_endpoint_id": affinity_binding.and_then(|binding| binding.endpoint_id),
            })
        });
    }

    let mut budget = crate::resilience::AttemptBudget::new(state.config.upstream_request_timeout);
    let mut exclusions = AttemptExclusions::default();
    let mut last_failure: Option<AttemptFailure> = None;
    let mut faulted_providers = HashSet::new();
    let mut last_attempted_provider_id = None;

    for (index, resolved) in plan.attempts.iter().enumerate() {
        if exclusions.should_skip(resolved) {
            continue;
        }

        if !budget.available() {
            break;
        }
        if !budget.target_available(
            resolved.provider.id,
            &resolved.upstream_model,
            resolved.provider.max_attempts,
            plan.model_fallback,
        ) {
            continue;
        }
        // Check eligibility before sleeping, then reserve atomically again after the delay.
        if !state
            .endpoint_health
            .snapshot(resolved.endpoint.id, util::now_ms())
            .available
            || !state
                .upstream_key_health
                .snapshot(resolved.key.id, util::now_ms())
                .available
            || !state
                .provider_runtime
                .snapshot(&resolved.provider, util::now_ms())
                .available
            || !state.quota.is_available(resolved.key.id, util::now_ms())
        {
            continue;
        }
        let before_backoff = Instant::now();
        if !budget.begin().await {
            break;
        }
        routing_trace.lock().backoff_ms += before_backoff.elapsed().as_millis() as i64;
        let Ok(mut reservation) = reserve_attempt(&state, resolved, util::now_ms()) else {
            routing_trace.lock().rejections.push(serde_json::json!({"provider_id": resolved.provider.id, "upstream_model": resolved.upstream_model, "stage": "runtime", "code": "runtime_reservation_unavailable", "message": "target became unavailable during backoff"}));
            continue;
        };
        let mut attempt_start = Instant::now();
        let provider_switched =
            last_attempted_provider_id.is_some_and(|id| id != resolved.provider.id);
        if provider_switched {
            routing_trace.lock().provider_switches += 1;
        }
        if last_attempted_provider_id != Some(resolved.provider.id) {
            state.metrics.record_provider_selection(provider_switched);
        }
        last_attempted_provider_id = Some(resolved.provider.id);
        let (mut out_body, responses_conversion_context) = if resolved
            .protocol
            .is_responses_via_chat()
        {
            match responses_request_to_chat(
                &body_bytes,
                &resolved.upstream_model,
                affinity_identity.as_ref(),
            ) {
                Ok(converted) => {
                    routing_trace.lock().conversion = Some(serde_json::json!({
                        "mode": "responses_via_chat",
                        "client_api_format": "responses",
                        "upstream_api_format": "chat_completions",
                        "warnings": converted.context.warnings,
                    }));
                    (converted.body, Some(converted.context))
                }
                Err(error) => {
                    reservation.neutral();
                    submit_err(
                        &mut telemetry_permit,
                        StatusCode::BAD_REQUEST,
                        "responses_via_chat_request_failed",
                        error.clone(),
                        Some(resolved.provider.id),
                        Some(resolved.endpoint.id),
                        Some(resolved.key.id),
                        Some(model_name.clone()),
                    );
                    record_request_metric(
                        Some(StatusCode::BAD_REQUEST.as_u16() as i32),
                        Some("responses_via_chat_request_failed"),
                    );
                    return http::json_error(StatusCode::BAD_REQUEST, error);
                }
            }
        } else if resolved.protocol.is_messages_conversion() {
            let via_responses = resolved.protocol.upstream_api_format == ApiFormat::Responses;
            let convert = if via_responses {
                messages_request_to_responses
            } else {
                messages_request_to_chat
            };
            let failure = if via_responses {
                "messages_via_responses_request_failed"
            } else {
                "messages_via_chat_request_failed"
            };
            match convert(
                &body_bytes,
                &resolved.upstream_model,
                affinity_identity.as_ref(),
            ) {
                Ok(converted) => {
                    routing_trace.lock().conversion = Some(serde_json::json!({
                        "mode": resolved.protocol.conversion_name(),
                        "client_api_format": "messages",
                        "upstream_api_format": api_format_name(resolved.protocol.upstream_api_format),
                        "warnings": converted.context.warnings,
                    }));
                    (converted.body, None)
                }
                Err(error) => {
                    reservation.neutral();
                    submit_err(
                        &mut telemetry_permit,
                        StatusCode::BAD_REQUEST,
                        failure,
                        error.clone(),
                        Some(resolved.provider.id),
                        Some(resolved.endpoint.id),
                        Some(resolved.key.id),
                        Some(model_name.clone()),
                    );
                    record_request_metric(
                        Some(StatusCode::BAD_REQUEST.as_u16() as i32),
                        Some(failure),
                    );
                    return proxy_error(api_format, StatusCode::BAD_REQUEST, error);
                }
            }
        } else if resolved.upstream_model == model_name
            || resolved.protocol.upstream_api_format == ApiFormat::Gemini
        {
            (body_bytes.slice(..), None)
        } else {
            let rewritten = if api_format == ApiFormat::AnthropicMessages {
                rewrite_root_string_field(&body_bytes, b"model", &resolved.upstream_model)
                    .map(Ok)
                    .unwrap_or_else(|| rewrite_model_name(&body_bytes, &resolved.upstream_model))
            } else {
                rewrite_model_name(&body_bytes, &resolved.upstream_model)
            };
            match rewritten {
                Ok(v) => (v, None),
                Err(_) => {
                    submit_err(
                        &mut telemetry_permit,
                        StatusCode::BAD_REQUEST,
                        "invalid_model",
                        "invalid model".to_string(),
                        None,
                        None,
                        None,
                        Some(model_name.clone()),
                    );
                    record_request_metric(
                        Some(StatusCode::BAD_REQUEST.as_u16() as i32),
                        Some("invalid_model"),
                    );
                    return proxy_error(api_format, StatusCode::BAD_REQUEST, "invalid model");
                }
            }
        };
        let is_codex_oauth = resolved.provider.provider_type == crate::codex_oauth::PROVIDER_TYPE;
        let mut codex_downstream_stream = None;
        if is_codex_oauth {
            match crate::codex_oauth::normalize_responses_request(
                &out_body,
                &resolved.upstream_model,
            ) {
                Ok((normalized, downstream_stream)) => {
                    out_body = normalized;
                    codex_downstream_stream = Some(downstream_stream);
                }
                Err(error) => {
                    reservation.neutral();
                    submit_err(
                        &mut telemetry_permit,
                        StatusCode::BAD_REQUEST,
                        "codex_request_normalization_failed",
                        error.clone(),
                        Some(resolved.provider.id),
                        Some(resolved.endpoint.id),
                        Some(resolved.key.id),
                        Some(model_name.clone()),
                    );
                    record_request_metric(
                        Some(StatusCode::BAD_REQUEST.as_u16() as i32),
                        Some("codex_request_normalization_failed"),
                    );
                    return http::json_error(StatusCode::BAD_REQUEST, error);
                }
            }
        }
        out_body = match resolved.provider.request_overrides.apply_body(
            out_body,
            resolved.protocol.upstream_api_format,
            &request_override_context,
        ) {
            Ok(body) => body,
            Err(error) => {
                reservation.neutral();
                let message = format!("failed to apply provider request body overrides: {error}");
                submit_err(
                    &mut telemetry_permit,
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "request_override_failed",
                    message.clone(),
                    Some(resolved.provider.id),
                    Some(resolved.endpoint.id),
                    Some(resolved.key.id),
                    Some(model_name.clone()),
                );
                record_request_metric(
                    Some(StatusCode::INTERNAL_SERVER_ERROR.as_u16() as i32),
                    Some("request_override_failed"),
                );
                return proxy_error(api_format, StatusCode::INTERNAL_SERVER_ERROR, message);
            }
        };

        let mut pre_include_usage_body: Option<Bytes> = None;
        if should_inject_include_usage(
            resolved.protocol.upstream_api_format,
            &info,
            resolved.provider.supports_include_usage,
            plan.runtime.inject_include_usage,
        ) && let Some(body) = ensure_include_usage(&out_body)
        {
            pre_include_usage_body = Some(out_body);
            out_body = body;
        }

        if !resolved.protocol.is_responses_via_chat() {
            out_body = encrypted_recovery.filter_known(&state.encrypted_content, out_body);
            routing_trace.lock().encrypted_content_recovery = encrypted_recovery.trace.clone();
        }
        let (upstream_reasoning_effort, mut upstream_service_tier) =
            crate::response_events::extract_request_telemetry_fields(&out_body);
        if is_codex_oauth && upstream_service_tier.as_deref() == Some("fast") {
            if let Some(rewritten) =
                rewrite_root_string_field(&out_body, b"service_tier", "priority")
            {
                out_body = rewritten;
                upstream_service_tier = Some("priority".to_string());
            } else if let Ok(borrowed) = serde_json::from_slice::<
                std::collections::BTreeMap<String, &serde_json::value::RawValue>,
            >(&out_body)
            {
                let mut root: std::collections::BTreeMap<
                    String,
                    std::borrow::Cow<'_, serde_json::value::RawValue>,
                > = borrowed
                    .into_iter()
                    .map(|(k, v)| (k, std::borrow::Cow::Borrowed(v)))
                    .collect();
                if let Ok(priority_raw) = serde_json::value::to_raw_value("priority") {
                    root.insert(
                        "service_tier".to_string(),
                        std::borrow::Cow::Owned(priority_raw),
                    );
                    let mut encoded = Vec::with_capacity(out_body.len() + 32);
                    if serde_json::to_writer(&mut encoded, &root).is_ok() {
                        out_body = Bytes::from(encoded);
                        upstream_service_tier = Some("priority".to_string());
                    }
                }
            }
        }
        request_efforts.lock().1 = upstream_reasoning_effort.clone();
        {
            let mut tiers = request_tiers.lock();
            tiers.1 = upstream_service_tier.clone();
            tiers.2 = None;
        }
        let upstream_path_and_query = upstream_path_and_query_for_model(
            request_path_and_query.as_ref(),
            resolved.protocol,
            operation,
            &resolved.upstream_model,
            gemini_stream,
        );
        let upstream_uri = match build_upstream_uri_for(
            resolved.protocol.upstream_api_format,
            &resolved.endpoint.base_url,
            upstream_path_and_query.as_ref(),
        ) {
            Ok(uri) => uri,
            Err(error) => {
                trace_attempt(
                    &routing_trace,
                    resolved,
                    Some(StatusCode::BAD_REQUEST.as_u16() as i32),
                    Some("invalid_upstream_uri"),
                    attempt_start.elapsed().as_millis() as i64,
                );
                reservation.finish(
                    AttemptOutcome::local_provider(
                        Some(StatusCode::BAD_REQUEST.as_u16() as i32),
                        "invalid_upstream_uri",
                        &error,
                        None,
                    ),
                    &state.metrics,
                );
                exclusions.note_attempt(resolved);
                exclusions.avoid_endpoint(resolved.endpoint.id);
                if !has_remaining_provider_candidate(
                    &plan.attempts,
                    index + 1,
                    &exclusions,
                    resolved.provider.id,
                ) {
                    note_affinity_failure(
                        &state,
                        resolved,
                        FailureScope::Provider,
                        affinity_identity.as_ref(),
                        &mut faulted_providers,
                    );
                }
                last_failure = Some(AttemptFailure::new(
                    resolved,
                    StatusCode::BAD_REQUEST,
                    "invalid_upstream_uri",
                    error.clone(),
                ));

                if has_remaining_candidate(&plan.attempts, index + 1, &exclusions) {
                    state.metrics.record_failover(FailoverKind::Endpoint);
                    continue;
                }

                submit_err(
                    &mut telemetry_permit,
                    StatusCode::BAD_REQUEST,
                    "invalid_upstream_uri",
                    error.clone(),
                    Some(resolved.provider.id),
                    Some(resolved.endpoint.id),
                    Some(resolved.key.id),
                    Some(model_name.clone()),
                );
                record_request_metric(
                    Some(StatusCode::BAD_REQUEST.as_u16() as i32),
                    Some("invalid_upstream_uri"),
                );
                return proxy_error(api_format, StatusCode::BAD_REQUEST, error);
            }
        };

        let prepared_codex_auth = if is_codex_oauth {
            match state
                .codex_oauth
                .prepare_auth(&state, resolved.key.id, false)
                .await
            {
                Ok(auth) => Some(auth),
                Err(error) => {
                    let status = error.http_status();
                    trace_attempt(
                        &routing_trace,
                        resolved,
                        Some(status.as_u16() as i32),
                        Some(error.code),
                        attempt_start.elapsed().as_millis() as i64,
                    );
                    reservation.finish(
                        AttemptOutcome::upstream_response(
                            status.as_u16() as i32,
                            Some(error.code),
                            Some(&error.message),
                            None,
                        ),
                        &state.metrics,
                    );
                    exclusions.note_attempt(resolved);
                    exclusions.avoid_key(resolved.key.id);
                    last_failure = Some(AttemptFailure::new(
                        resolved,
                        status,
                        error.code,
                        error.message.clone(),
                    ));
                    if has_remaining_candidate(&plan.attempts, index + 1, &exclusions) {
                        state.metrics.record_failover(FailoverKind::Key);
                        continue;
                    }
                    submit_err(
                        &mut telemetry_permit,
                        status,
                        error.code,
                        error.message.clone(),
                        Some(resolved.provider.id),
                        Some(resolved.endpoint.id),
                        Some(resolved.key.id),
                        Some(model_name.clone()),
                    );
                    record_request_metric(Some(status.as_u16() as i32), Some(error.code));
                    return http::json_error(status, error.message);
                }
            }
        } else {
            None
        };

        if let Some(auth) = prepared_codex_auth.as_ref() {
            match crate::codex_oauth::scope_request_installation(&out_body, &auth.installation_id) {
                Ok(body) => out_body = body,
                Err(error) => {
                    reservation.neutral();
                    submit_err(
                        &mut telemetry_permit,
                        StatusCode::BAD_REQUEST,
                        "codex_request_normalization_failed",
                        error.clone(),
                        Some(resolved.provider.id),
                        Some(resolved.endpoint.id),
                        Some(resolved.key.id),
                        Some(model_name.clone()),
                    );
                    record_request_metric(
                        Some(StatusCode::BAD_REQUEST.as_u16() as i32),
                        Some("codex_request_normalization_failed"),
                    );
                    return http::json_error(StatusCode::BAD_REQUEST, error);
                }
            }
        }
        let upstream_secret = prepared_codex_auth
            .as_ref()
            .map_or(resolved.key.secret.as_str(), |auth| {
                auth.access_token.as_str()
            });
        let mut headers = build_upstream_headers_for(
            resolved.protocol,
            &request_headers,
            out_body.len(),
            upstream_secret,
        );
        if let Some(auth) = prepared_codex_auth.as_ref() {
            let codex_version = state.runtime_settings.codex_client_version();
            crate::codex_oauth::apply_codex_headers(&mut headers, auth, &codex_version);
        }
        if let Err(error) = resolved.provider.request_overrides.apply_headers(
            &mut headers,
            resolved.protocol.upstream_api_format,
            &request_override_context,
        ) {
            reservation.neutral();
            let message = format!("failed to apply provider request header overrides: {error}");
            submit_err(
                &mut telemetry_permit,
                StatusCode::INTERNAL_SERVER_ERROR,
                "request_override_failed",
                message.clone(),
                Some(resolved.provider.id),
                Some(resolved.endpoint.id),
                Some(resolved.key.id),
                Some(model_name.clone()),
            );
            record_request_metric(
                Some(StatusCode::INTERNAL_SERVER_ERROR.as_u16() as i32),
                Some("request_override_failed"),
            );
            return proxy_error(api_format, StatusCode::INTERNAL_SERVER_ERROR, message);
        }

        if !reservation.is_current() {
            reservation.neutral();
            continue;
        }
        routing_trace.lock().attempts_sent += 1;
        budget.note_send_for_target(resolved.provider.id, &resolved.upstream_model);
        state.metrics.record_upstream_attempt();
        let mut upstream_response = dispatch_upstream_request_with_timeout(
            &state,
            &request_method,
            request_version,
            &headers,
            &out_body,
            upstream_uri.clone(),
            budget
                .remaining()
                .min(provider_timeout(&resolved.provider, &state)),
            resolved.provider.proxy_url.as_deref(),
        )
        .await;

        let mut oauth_replayed = false;
        if is_codex_oauth
            && budget.available()
            && budget.target_available(
                resolved.provider.id,
                &resolved.upstream_model,
                resolved.provider.max_attempts,
                plan.model_fallback,
            )
            && upstream_response
                .as_ref()
                .is_ok_and(|response| response.status() == StatusCode::UNAUTHORIZED)
            && let Ok(refreshed) = state
                .codex_oauth
                .prepare_auth(&state, resolved.key.id, true)
                .await
        {
            let mut retry_headers = build_upstream_headers_for(
                resolved.protocol,
                &request_headers,
                out_body.len(),
                &refreshed.access_token,
            );
            let codex_version = state.runtime_settings.codex_client_version();
            crate::codex_oauth::apply_codex_headers(&mut retry_headers, &refreshed, &codex_version);
            if let Err(error) = resolved.provider.request_overrides.apply_headers(
                &mut retry_headers,
                resolved.protocol.upstream_api_format,
                &request_override_context,
            ) {
                reservation.neutral();
                let message = format!("failed to apply provider request header overrides: {error}");
                submit_err(
                    &mut telemetry_permit,
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "request_override_failed",
                    message.clone(),
                    Some(resolved.provider.id),
                    Some(resolved.endpoint.id),
                    Some(resolved.key.id),
                    Some(model_name.clone()),
                );
                record_request_metric(
                    Some(StatusCode::INTERNAL_SERVER_ERROR.as_u16() as i32),
                    Some("request_override_failed"),
                );
                return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, message);
            }
            let before_backoff = Instant::now();
            if !budget.begin().await {
                reservation.neutral();
                last_failure = Some(AttemptFailure::new(
                    resolved,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "upstream_retry_exhausted",
                    "upstream retry deadline reached".into(),
                ));
                break;
            }
            routing_trace.lock().backoff_ms += before_backoff.elapsed().as_millis() as i64;
            if !reservation.is_current() {
                trace_attempt(
                    &routing_trace,
                    resolved,
                    Some(401),
                    Some("oauth_token_refresh"),
                    attempt_start.elapsed().as_millis() as i64,
                );
                reservation.neutral();
                continue;
            }
            routing_trace.lock().attempts_sent += 1;
            budget.note_send_for_target(resolved.provider.id, &resolved.upstream_model);
            state.provider_runtime.record_error(
                resolved.provider.id,
                resolved.endpoint.id,
                resolved.key.id,
                "OAuth authentication replay".into(),
                Some(401),
            );
            oauth_replayed = true;
            trace_attempt(
                &routing_trace,
                resolved,
                Some(401),
                Some("oauth_token_refresh"),
                attempt_start.elapsed().as_millis() as i64,
            );
            state.metrics.record_upstream_attempt();
            attempt_start = Instant::now();
            upstream_response = dispatch_upstream_request_with_timeout(
                &state,
                &request_method,
                request_version,
                &retry_headers,
                &out_body,
                upstream_uri.clone(),
                budget
                    .remaining()
                    .min(provider_timeout(&resolved.provider, &state)),
                resolved.provider.proxy_url.as_deref(),
            )
            .await;
            headers = retry_headers;
        }

        if encrypted_recovery.enabled
            && !resolved.protocol.is_responses_via_chat()
            && let Ok(response) = &mut upstream_response
            && encrypted_content_rejected(
                response,
                budget
                    .remaining()
                    .min(provider_timeout(&resolved.provider, &state)),
            )
            .await
        {
            encrypted_recovery.record_failure(&state.encrypted_content, &out_body);
            if encrypted_recovery.can_retry()
                && budget.available()
                && budget.target_available(
                    resolved.provider.id,
                    &resolved.upstream_model,
                    resolved.provider.max_attempts,
                    plan.model_fallback,
                )
                && let Some(cleaned) = encrypted_recovery.prepare_retry(&out_body, false)
            {
                let before_backoff = Instant::now();
                if budget.begin().await && reservation.is_current() {
                    routing_trace.lock().backoff_ms += before_backoff.elapsed().as_millis() as i64;
                    trace_attempt(
                        &routing_trace,
                        resolved,
                        Some(400),
                        Some("invalid_encrypted_content"),
                        attempt_start.elapsed().as_millis() as i64,
                    );
                    headers.insert(CONTENT_LENGTH, HeaderValue::from(cleaned.len()));
                    budget.note_send_for_target(resolved.provider.id, &resolved.upstream_model);
                    {
                        let mut trace = routing_trace.lock();
                        trace.attempts_sent += 1;
                        trace.encrypted_content_recovery = encrypted_recovery.trace.clone();
                    }
                    state.metrics.record_upstream_attempt();
                    log::info!(
                        "encrypted content recovery: transport=http provider_id={} upstream_key_id={} stripped_items={}",
                        resolved.provider.id,
                        resolved.key.id,
                        encrypted_recovery.trace.stripped_items
                    );
                    attempt_start = Instant::now();
                    upstream_response = dispatch_upstream_request_with_timeout(
                        &state,
                        &request_method,
                        request_version,
                        &headers,
                        &cleaned,
                        upstream_uri.clone(),
                        budget
                            .remaining()
                            .min(provider_timeout(&resolved.provider, &state)),
                        resolved.provider.proxy_url.as_deref(),
                    )
                    .await;
                }
            }
        }

        if let Some(without_include_usage) = pre_include_usage_body.take()
            && let Ok(response) = &mut upstream_response
            && response.status() == StatusCode::BAD_REQUEST
            && budget.available()
            && budget.target_available(
                resolved.provider.id,
                &resolved.upstream_model,
                resolved.provider.max_attempts,
                plan.model_fallback,
            )
            && reservation.is_current()
        {
            let err_preview = peek_replay_body_bytes(
                response.body_mut(),
                16 * 1024,
                budget
                    .remaining()
                    .min(provider_timeout(&resolved.provider, &state)),
            )
            .await;
            if error_rejects_injected_include_usage(&err_preview) && budget.begin().await {
                trace_attempt(
                    &routing_trace,
                    resolved,
                    Some(400),
                    Some("include_usage_fallback"),
                    attempt_start.elapsed().as_millis() as i64,
                );
                headers.insert(
                    CONTENT_LENGTH,
                    HeaderValue::from(without_include_usage.len()),
                );
                budget.note_send_for_target(resolved.provider.id, &resolved.upstream_model);
                routing_trace.lock().attempts_sent += 1;
                state.metrics.record_upstream_attempt();
                attempt_start = Instant::now();
                upstream_response = dispatch_upstream_request_with_timeout(
                    &state,
                    &request_method,
                    request_version,
                    &headers,
                    &without_include_usage,
                    upstream_uri,
                    budget
                        .remaining()
                        .min(provider_timeout(&resolved.provider, &state)),
                    resolved.provider.proxy_url.as_deref(),
                )
                .await;
            }
        }

        let upstream_resp = match upstream_response {
            Ok(response) => response,
            Err(error) => {
                let (status, error_type, error_message) = dispatch_error_to_http(error, &state);
                trace_attempt(
                    &routing_trace,
                    resolved,
                    Some(status.as_u16() as i32),
                    Some(error_type),
                    attempt_start.elapsed().as_millis() as i64,
                );

                reservation.finish(
                    AttemptOutcome::local_provider(
                        Some(status.as_u16() as i32),
                        error_type,
                        &error_message,
                        None,
                    ),
                    &state.metrics,
                );
                exclusions.note_attempt(resolved);
                exclusions.avoid_endpoint(resolved.endpoint.id);
                if !has_remaining_provider_candidate(
                    &plan.attempts,
                    index + 1,
                    &exclusions,
                    resolved.provider.id,
                ) {
                    note_affinity_failure(
                        &state,
                        resolved,
                        FailureScope::Provider,
                        affinity_identity.as_ref(),
                        &mut faulted_providers,
                    );
                }
                last_failure = Some(AttemptFailure::new(
                    resolved,
                    status,
                    error_type,
                    error_message.clone(),
                ));

                if has_remaining_candidate(&plan.attempts, index + 1, &exclusions) {
                    state.metrics.record_failover(FailoverKind::Endpoint);
                    continue;
                }

                submit_err(
                    &mut telemetry_permit,
                    status,
                    error_type,
                    error_message.clone(),
                    Some(resolved.provider.id),
                    Some(resolved.endpoint.id),
                    Some(resolved.key.id),
                    Some(model_name.clone()),
                );
                record_request_metric(Some(status.as_u16() as i32), Some(error_type));
                return retry_error_response(
                    api_format,
                    status,
                    error_message,
                    plan_retry_at(&state, &plan),
                );
            }
        };

        let mut upstream_resp = upstream_resp;
        let t_stream_ms = upstream_response_elapsed_ms(&upstream_resp, start);
        let status_code = upstream_resp.status();
        let status_i32 = status_code.as_u16() as i32;
        let strict_responses_usage =
            resolved.protocol.conversion == Some(ConversionMode::MessagesViaResponses);
        let same_provider_model_fallback = has_same_provider_model_fallback(
            &plan.attempts,
            index + 1,
            resolved,
            plan.model_fallback,
        );
        let defer_key_quota_cooldown =
            matches!(status_i32, 402 | 429) && same_provider_model_fallback && budget.available();
        if !defer_key_quota_cooldown {
            state.quota.observe_response(
                resolved.key.id,
                status_i32,
                upstream_resp.headers(),
                util::now_ms(),
                state.config.rate_limit_fallback_cooldown,
            );
            if matches!(status_i32, 402 | 429)
                && let Some(until) = state
                    .quota
                    .snapshot(resolved.key.id, util::now_ms())
                    .cooldown_until_ms
            {
                state
                    .upstream_key_health
                    .defer_until(resolved.key.id, until);
            }
            clamp_codex_quota_block(
                &state,
                &resolved.provider.provider_type,
                resolved.key.id,
                util::now_ms(),
            );
        }
        if oauth_replayed && status_code == StatusCode::UNAUTHORIZED {
            let _ = state
                .db
                .update_codex_auth_status(
                    resolved.key.id,
                    crate::codex_oauth::AUTH_STATUS_REAUTH_REQUIRED,
                    Some("upstream rejected the refreshed access token"),
                    util::now_ms(),
                )
                .await;
            state.caches.upstream.invalidate();
        }
        let has_alternate_model_candidate = status_i32 == 400
            && budget.available()
            && plan.attempts[index + 1..].iter().any(|candidate| {
                (candidate.provider.id != resolved.provider.id
                    || candidate.upstream_model != resolved.upstream_model)
                    && !exclusions.should_skip(candidate)
                    && budget.target_available(
                        candidate.provider.id,
                        &candidate.upstream_model,
                        candidate.provider.max_attempts,
                        plan.model_fallback,
                    )
            });
        let model_scoped_400 = if has_alternate_model_candidate {
            let preview = peek_replay_body_bytes(
                upstream_resp.body_mut(),
                16 * 1024,
                budget
                    .remaining()
                    .min(provider_timeout(&resolved.provider, &state)),
            )
            .await;
            upstream_error_is_model_scoped(&preview)
        } else {
            false
        };
        let retry_candidate = should_retry_response_status(status_i32) || model_scoped_400;
        let response_has_usage = if should_retry_response_status(status_i32) {
            let is_sse = upstream_resp
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.contains("text/event-stream"));
            retry_body_has_usage(
                upstream_resp.body_mut(),
                api_format_name(resolved.protocol.upstream_api_format),
                strict_responses_usage,
                is_sse,
                budget
                    .remaining()
                    .min(provider_timeout(&resolved.provider, &state)),
            )
            .await
        } else {
            false
        };
        if retry_candidate && !response_has_usage {
            exclusions.note_attempt(resolved);
            let buffered_error_bytes = upstream_resp
                .body()
                .buffered
                .iter()
                .filter_map(Frame::data_ref)
                .flat_map(|bytes| bytes.iter().copied())
                .collect::<Vec<_>>();
            let failure_scope = if model_scoped_400 {
                FailureScope::Model
            } else {
                classify_response_scope_with_bytes(
                    Some(status_i32),
                    OutcomeOrigin::UpstreamResponse,
                    &buffered_error_bytes,
                )
            };
            let failover_kind = match failure_scope {
                FailureScope::Model => {
                    exclusions.avoid_provider_model(resolved.provider.id, &resolved.upstream_model);
                    FailoverKind::Generic
                }
                FailureScope::Quota => {
                    if same_provider_model_fallback {
                        exclusions.avoid_key_model(resolved.key.id, &resolved.upstream_model);
                    } else {
                        exclusions.avoid_key(resolved.key.id);
                    }
                    FailoverKind::Key
                }
                FailureScope::Key => {
                    if status_i32 == 403 && same_provider_model_fallback {
                        exclusions.avoid_key_model(resolved.key.id, &resolved.upstream_model);
                    } else {
                        exclusions.avoid_key(resolved.key.id);
                    }
                    FailoverKind::Key
                }
                FailureScope::Provider => {
                    if same_provider_model_fallback {
                        exclusions
                            .avoid_endpoint_model(resolved.endpoint.id, &resolved.upstream_model);
                    } else {
                        exclusions.avoid_endpoint(resolved.endpoint.id);
                    }
                    FailoverKind::Endpoint
                }
                FailureScope::Success | FailureScope::Client => FailoverKind::Generic,
            };
            let error_message = format!("retryable upstream status {status_i32}");
            last_failure = Some(AttemptFailure::new(
                resolved,
                status_code,
                "upstream_retry_status",
                error_message.clone(),
            ));
            let has_next_candidate = budget.available()
                && plan.attempts[index + 1..].iter().any(|candidate| {
                    !exclusions.should_skip(candidate)
                        && budget.target_available(
                            candidate.provider.id,
                            &candidate.upstream_model,
                            candidate.provider.max_attempts,
                            plan.model_fallback,
                        )
                });
            // When falling back to a different model on the same provider after a potentially
            // model-scoped HTTP status (402/403/429/5xx), keep the shared endpoint/key open
            // for the immediate fallback attempt; if the fallback also fails, normal health
            // penalties apply on that final attempt.
            let defer_health_penalty = same_provider_model_fallback
                && (matches!(failure_scope, FailureScope::Quota | FailureScope::Provider)
                    || (failure_scope == FailureScope::Key && status_i32 == 403));
            if has_next_candidate {
                if defer_health_penalty {
                    reservation.neutral();
                } else {
                    reservation.finish_with_scope(
                        AttemptOutcome::upstream_response(
                            status_i32,
                            Some("upstream_retry_status"),
                            Some(&error_message),
                            Some(t_stream_ms),
                        ),
                        failure_scope,
                        &state.metrics,
                    );
                    if failure_scope == FailureScope::Provider
                        && let Some(delay) = crate::resilience::retry_after_ms(
                            upstream_resp.headers(),
                            util::now_ms(),
                        )
                    {
                        state.endpoint_health.defer_until(
                            resolved.endpoint.id,
                            util::now_ms().saturating_add(delay),
                        );
                    }
                }
                trace_attempt(
                    &routing_trace,
                    resolved,
                    Some(status_i32),
                    Some("upstream_retry_status"),
                    attempt_start.elapsed().as_millis() as i64,
                );
                if !has_remaining_provider_candidate(
                    &plan.attempts,
                    index + 1,
                    &exclusions,
                    resolved.provider.id,
                ) {
                    note_affinity_failure(
                        &state,
                        resolved,
                        failure_scope,
                        affinity_identity.as_ref(),
                        &mut faulted_providers,
                    );
                }
                state.metrics.record_failover(failover_kind);
                drop(upstream_resp);
                continue;
            }
            reservation.finish_with_scope(
                AttemptOutcome::upstream_response(
                    status_i32,
                    Some("upstream_retry_status"),
                    Some(&error_message),
                    Some(t_stream_ms),
                ),
                failure_scope,
                &state.metrics,
            );
            if failure_scope == FailureScope::Provider
                && let Some(delay) =
                    crate::resilience::retry_after_ms(upstream_resp.headers(), util::now_ms())
            {
                state
                    .endpoint_health
                    .defer_until(resolved.endpoint.id, util::now_ms().saturating_add(delay));
            }
        }

        let (mut resp_parts, body) = upstream_resp.into_parts();

        let is_sse = resp_parts
            .headers
            .get(hyper::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|ct| ct.contains("text/event-stream"))
            .unwrap_or(false);
        let upstream_api_format_str = api_format_name(resolved.protocol.upstream_api_format);
        let tap_config = TapConfig {
            api_key_id: api_key.id,
            db: state.db.clone(),
            _key_usage_permit: key_usage_permit.clone(),
            log_enabled: api_key.log_enabled,
            provider_id: Some(resolved.provider.id),
            endpoint_id: Some(resolved.endpoint.id),
            upstream_key_id: Some(resolved.key.id),
            api_format: api_format_str,
            upstream_api_format: upstream_api_format_str,
            model: Some(model_name.clone()),
            upstream_model: resolved.upstream_model.clone(),
            http_status: Some(resp_parts.status.as_u16() as i32),
            t_stream_ms: Some(t_stream_ms),
            start,
            attempt_start,
            is_sse,
            raw_responses_usage: strict_responses_usage && !status_code.is_success(),
            price: resolved.price.clone(),
            usage_capture_bytes: plan.runtime.usage_capture_bytes,
            usage_capture_tail_bytes: plan.runtime.usage_capture_tail_bytes,
            provider: resolved.provider.clone(),
            metrics: state.metrics.clone(),
            affinity: state.affinity.clone(),
            affinity_identity: affinity_identity.clone(),
            affinity_binding,
            affinity_should_migrate: affinity_binding.is_some_and(|binding| {
                let effective_key_id =
                    provider_binds_key_affinity(&resolved.provider).then_some(resolved.key.id);
                binding.provider_id != resolved.provider.id
                    || binding.upstream_key_id != effective_key_id
                    || binding.endpoint_id != Some(resolved.endpoint.id)
                    || faulted_providers.contains(&binding.provider_id)
            }),
            routing_trace: routing_trace.clone(),
            codex_state: is_codex_oauth.then(|| state.clone()),
            read_timeout: provider_timeout(&resolved.provider, &state),
            first_read_deadline: time::Instant::now()
                + budget
                    .remaining()
                    .min(provider_timeout(&resolved.provider, &state)),
            stream_max_deadline: time::Instant::from_std(start + state.config.upstream_stream_max),
            client_duration_ms: None,
            terminal_observed: false,
            requested_reasoning_effort: request_efforts.lock().0.clone(),
            upstream_reasoning_effort,
            requested_service_tier: request_tiers.lock().0.clone(),
            upstream_service_tier,
            service_tier: None,
            conversion_mode: resolved.protocol.conversion_name(),
        };
        if !status_code.is_success() {
            if should_retry_response_status(status_i32) {
                add_retry_after(&mut resp_parts.headers, plan_retry_at(&state, &plan));
            }
            let tap = ProxyTapBody::new(body, tap_config, telemetry_permit.take(), reservation);
            if resolved.protocol.conversion == Some(ConversionMode::MessagesViaResponses) {
                let payload = time::timeout(
                    budget
                        .remaining()
                        .min(provider_timeout(&resolved.provider, &state)),
                    Limited::new(tap, state.config.max_request_bytes).collect(),
                )
                .await;
                let error = match payload {
                    Ok(Ok(body)) => serde_json::from_slice::<Value>(&body.to_bytes()).ok(),
                    _ => None,
                };
                let detail = error
                    .as_ref()
                    .and_then(|value| value.pointer("/error/message"))
                    .and_then(Value::as_str);
                let mut response = proxy_error(
                    api_format,
                    status_code,
                    detail.map(str::to_owned).unwrap_or_else(|| {
                        format!("Responses upstream returned HTTP {status_i32}")
                    }),
                );
                for name in ["retry-after", "x-request-id", "request-id"] {
                    if let Some(value) = resp_parts.headers.get(name) {
                        response.headers_mut().insert(name, value.clone());
                    }
                }
                return response;
            }
            return Response::from_parts(resp_parts, http::boxed(tap));
        }
        if is_codex_oauth && codex_downstream_stream == Some(false) {
            if !is_sse {
                reservation.finish(
                    AttemptOutcome::local_provider(
                        Some(StatusCode::BAD_GATEWAY.as_u16() as i32),
                        "codex_stream_expected",
                        "Codex returned a non-streaming response to a forced streaming request",
                        Some(t_stream_ms),
                    ),
                    &state.metrics,
                );
                return http::json_error(
                    StatusCode::BAD_GATEWAY,
                    "Codex returned an unexpected non-streaming response",
                );
            }
            let tap = ProxyTapBody::new(body, tap_config, telemetry_permit.take(), reservation);
            let collected = match Limited::new(tap, CODEX_NON_STREAM_MAX_BYTES)
                .collect()
                .await
            {
                Ok(collected) => collected.to_bytes(),
                Err(error) => {
                    return http::json_error(
                        StatusCode::BAD_GATEWAY,
                        format!("Codex response aggregation failed: {error}"),
                    );
                }
            };
            let completed =
                match crate::codex_oauth::collect_completed_response_from_sse(&collected) {
                    Ok(completed) => completed,
                    Err(error) => return http::json_error(StatusCode::BAD_GATEWAY, error),
                };
            resp_parts.headers.insert(
                CONTENT_TYPE,
                HeaderValue::from_static("application/json; charset=utf-8"),
            );
            if let Ok(length) = HeaderValue::from_str(&completed.len().to_string()) {
                resp_parts.headers.insert(CONTENT_LENGTH, length);
            }
            return Response::from_parts(resp_parts, http::boxed(Full::new(completed)));
        }
        let body = if is_sse {
            let mut observed_service_tier = None;
            match preflight_sse(
                body,
                upstream_api_format_str,
                strict_responses_usage,
                state
                    .config
                    .stream_preflight_timeout
                    .min(budget.remaining())
                    .min(provider_timeout(&resolved.provider, &state)),
                state.config.stream_preflight_max_bytes,
                &mut observed_service_tier,
            )
            .await
            {
                Ok(body) => body,
                Err(error) => {
                    request_tiers.lock().2 = observed_service_tier;
                    trace_attempt(
                        &routing_trace,
                        resolved,
                        Some(StatusCode::BAD_GATEWAY.as_u16() as i32),
                        Some("upstream_sse_preflight_failed"),
                        attempt_start.elapsed().as_millis() as i64,
                    );
                    reservation.finish(
                        AttemptOutcome::local_provider(
                            Some(StatusCode::BAD_GATEWAY.as_u16() as i32),
                            "upstream_sse_preflight_failed",
                            &error,
                            Some(t_stream_ms),
                        ),
                        &state.metrics,
                    );
                    exclusions.note_attempt(resolved);
                    exclusions.avoid_endpoint(resolved.endpoint.id);
                    if !has_remaining_provider_candidate(
                        &plan.attempts,
                        index + 1,
                        &exclusions,
                        resolved.provider.id,
                    ) {
                        note_affinity_failure(
                            &state,
                            resolved,
                            FailureScope::Provider,
                            affinity_identity.as_ref(),
                            &mut faulted_providers,
                        );
                    }
                    last_failure = Some(AttemptFailure::new(
                        resolved,
                        StatusCode::BAD_GATEWAY,
                        "upstream_sse_preflight_failed",
                        error.clone(),
                    ));
                    if has_remaining_candidate(&plan.attempts, index + 1, &exclusions) {
                        state.metrics.record_failover(FailoverKind::Endpoint);
                        continue;
                    }
                    submit_err(
                        &mut telemetry_permit,
                        StatusCode::BAD_GATEWAY,
                        "upstream_sse_preflight_failed",
                        error.clone(),
                        Some(resolved.provider.id),
                        Some(resolved.endpoint.id),
                        Some(resolved.key.id),
                        Some(model_name.clone()),
                    );
                    record_request_metric(
                        Some(StatusCode::BAD_GATEWAY.as_u16() as i32),
                        Some("upstream_sse_preflight_failed"),
                    );
                    return proxy_error(api_format, StatusCode::BAD_GATEWAY, error);
                }
            }
        } else {
            body
        };

        if resolved.protocol.is_responses_via_chat() {
            resp_parts.headers.remove(CONTENT_LENGTH);
            let context = responses_conversion_context.unwrap_or_default();
            if is_sse {
                resp_parts.headers.insert(
                    CONTENT_TYPE,
                    hyper::header::HeaderValue::from_static("text/event-stream; charset=utf-8"),
                );
                let converted =
                    ConvertedSseBody::responses(body, context, state.config.max_request_bytes);
                let tap = ProxyTapBody::with_timeout_handler(
                    converted,
                    tap_config,
                    telemetry_permit.take(),
                    reservation,
                    |body, message| body.project().converter.fail_stream(message),
                );
                return Response::from_parts(resp_parts, http::boxed(tap));
            }

            let collected = match time::timeout(
                budget
                    .remaining()
                    .min(provider_timeout(&resolved.provider, &state)),
                Limited::new(body, state.config.max_request_bytes).collect(),
            )
            .await
            {
                Ok(Ok(collected)) => collected.to_bytes(),
                result => {
                    let message = match result {
                        Ok(Err(error)) => error.to_string(),
                        _ => "upstream response deadline exceeded".into(),
                    };
                    reservation.finish(
                        AttemptOutcome::local_provider(
                            Some(StatusCode::BAD_GATEWAY.as_u16() as i32),
                            "responses_via_chat_response_too_large",
                            &message,
                            Some(t_stream_ms),
                        ),
                        &state.metrics,
                    );
                    trace_attempt(
                        &routing_trace,
                        resolved,
                        Some(StatusCode::BAD_GATEWAY.as_u16() as i32),
                        Some("responses_via_chat_response_too_large"),
                        attempt_start.elapsed().as_millis() as i64,
                    );
                    exclusions.note_attempt(resolved);
                    exclusions.avoid_endpoint(resolved.endpoint.id);
                    last_failure = Some(AttemptFailure::new(
                        resolved,
                        StatusCode::BAD_GATEWAY,
                        "responses_via_chat_response_too_large",
                        message.clone(),
                    ));
                    if has_remaining_candidate(&plan.attempts, index + 1, &exclusions) {
                        state.metrics.record_failover(FailoverKind::Endpoint);
                        continue;
                    }
                    submit_err(
                        &mut telemetry_permit,
                        StatusCode::BAD_GATEWAY,
                        "responses_via_chat_response_too_large",
                        message,
                        Some(resolved.provider.id),
                        Some(resolved.endpoint.id),
                        Some(resolved.key.id),
                        Some(model_name.clone()),
                    );
                    record_request_metric(
                        Some(StatusCode::BAD_GATEWAY.as_u16() as i32),
                        Some("responses_via_chat_response_too_large"),
                    );
                    return proxy_error(
                        api_format,
                        StatusCode::BAD_GATEWAY,
                        "converted upstream response exceeded the configured buffer",
                    );
                }
            };
            let converted = match chat_response_to_responses(&collected, &context) {
                Ok(converted) => converted,
                Err(error) => {
                    reservation.finish(
                        AttemptOutcome::local_provider(
                            Some(StatusCode::BAD_GATEWAY.as_u16() as i32),
                            "responses_via_chat_response_failed",
                            &error,
                            Some(t_stream_ms),
                        ),
                        &state.metrics,
                    );
                    trace_attempt(
                        &routing_trace,
                        resolved,
                        Some(StatusCode::BAD_GATEWAY.as_u16() as i32),
                        Some("responses_via_chat_response_failed"),
                        attempt_start.elapsed().as_millis() as i64,
                    );
                    exclusions.note_attempt(resolved);
                    exclusions.avoid_endpoint(resolved.endpoint.id);
                    last_failure = Some(AttemptFailure::new(
                        resolved,
                        StatusCode::BAD_GATEWAY,
                        "responses_via_chat_response_failed",
                        error.clone(),
                    ));
                    if has_remaining_candidate(&plan.attempts, index + 1, &exclusions) {
                        state.metrics.record_failover(FailoverKind::Endpoint);
                        continue;
                    }
                    submit_err(
                        &mut telemetry_permit,
                        StatusCode::BAD_GATEWAY,
                        "responses_via_chat_response_failed",
                        error.clone(),
                        Some(resolved.provider.id),
                        Some(resolved.endpoint.id),
                        Some(resolved.key.id),
                        Some(model_name.clone()),
                    );
                    record_request_metric(
                        Some(StatusCode::BAD_GATEWAY.as_u16() as i32),
                        Some("responses_via_chat_response_failed"),
                    );
                    return proxy_error(api_format, StatusCode::BAD_GATEWAY, error);
                }
            };
            resp_parts.headers.insert(
                CONTENT_TYPE,
                hyper::header::HeaderValue::from_static("application/json; charset=utf-8"),
            );
            if let Ok(length) = hyper::header::HeaderValue::from_str(&converted.len().to_string()) {
                resp_parts.headers.insert(CONTENT_LENGTH, length);
            }
            let tap = ProxyTapBody::new(
                Full::new(converted),
                tap_config,
                telemetry_permit.take(),
                reservation,
            );
            return Response::from_parts(resp_parts, http::boxed(tap));
        }

        if resolved.protocol.is_messages_conversion() {
            let via_responses = resolved.protocol.upstream_api_format == ApiFormat::Responses;
            resp_parts.headers.remove(CONTENT_LENGTH);
            if is_sse {
                resp_parts.headers.insert(
                    CONTENT_TYPE,
                    hyper::header::HeaderValue::from_static("text/event-stream; charset=utf-8"),
                );
                if via_responses {
                    let converted = ConvertedSseBody::messages_from_responses(
                        body,
                        &model_name,
                        state.config.max_request_bytes,
                    );
                    let tap = ProxyTapBody::with_handlers(
                        converted,
                        tap_config,
                        telemetry_permit.take(),
                        reservation,
                        |body, message| body.project().converter.fail_stream(message),
                        |body| match body.project().converter {
                            SseConverter::MessagesFromResponses(converter) => {
                                Some(converter.reported_usage())
                            }
                            _ => None,
                        },
                    );
                    return Response::from_parts(resp_parts, http::boxed(tap));
                }
                let converted = ConvertedSseBody::messages(body, state.config.max_request_bytes);
                let tap =
                    ProxyTapBody::new(converted, tap_config, telemetry_permit.take(), reservation);
                return Response::from_parts(resp_parts, http::boxed(tap));
            }

            let buffer_error = if via_responses {
                "messages_via_responses_response_too_large"
            } else {
                "messages_via_chat_response_too_large"
            };
            let conversion_error = if via_responses {
                "messages_via_responses_response_failed"
            } else {
                "messages_via_chat_response_failed"
            };
            let collected = match time::timeout(
                budget
                    .remaining()
                    .min(provider_timeout(&resolved.provider, &state)),
                Limited::new(body, state.config.max_request_bytes).collect(),
            )
            .await
            {
                Ok(Ok(collected)) => collected.to_bytes(),
                result => {
                    let message = match result {
                        Ok(Err(error)) => error.to_string(),
                        _ => "upstream response deadline exceeded".into(),
                    };
                    reservation.finish(
                        AttemptOutcome::local_provider(
                            Some(StatusCode::BAD_GATEWAY.as_u16() as i32),
                            buffer_error,
                            &message,
                            Some(t_stream_ms),
                        ),
                        &state.metrics,
                    );
                    trace_attempt(
                        &routing_trace,
                        resolved,
                        Some(StatusCode::BAD_GATEWAY.as_u16() as i32),
                        Some(buffer_error),
                        attempt_start.elapsed().as_millis() as i64,
                    );
                    exclusions.note_attempt(resolved);
                    exclusions.avoid_endpoint(resolved.endpoint.id);
                    last_failure = Some(AttemptFailure::new(
                        resolved,
                        StatusCode::BAD_GATEWAY,
                        buffer_error,
                        message.clone(),
                    ));
                    if has_remaining_candidate(&plan.attempts, index + 1, &exclusions) {
                        state.metrics.record_failover(FailoverKind::Endpoint);
                        continue;
                    }
                    submit_err(
                        &mut telemetry_permit,
                        StatusCode::BAD_GATEWAY,
                        buffer_error,
                        message,
                        Some(resolved.provider.id),
                        Some(resolved.endpoint.id),
                        Some(resolved.key.id),
                        Some(model_name.clone()),
                    );
                    record_request_metric(
                        Some(StatusCode::BAD_GATEWAY.as_u16() as i32),
                        Some(buffer_error),
                    );
                    return proxy_error(
                        api_format,
                        StatusCode::BAD_GATEWAY,
                        "converted upstream response exceeded the configured buffer",
                    );
                }
            };
            let mut reported_usage = None;
            let encoded = if via_responses {
                serde_json::from_slice::<Value>(&collected)
                    .map_err(|error| error.to_string())
                    .and_then(|response| {
                        reported_usage = Some(parse_reported_usage(&response["usage"]));
                        responses_response_to_messages(&response, &model_name)
                    })
            } else {
                chat_response_to_messages(&collected, &model_name)
            };
            let converted = match encoded {
                Ok(converted) => converted,
                Err(error) if reported_usage.flatten().is_some() => {
                    // The upstream reported real usage before response conversion failed.
                    let mut failed_config = tap_config;
                    failed_config.http_status = Some(StatusCode::BAD_GATEWAY.as_u16() as i32);
                    let (parts, body) =
                        proxy_error(api_format, StatusCode::BAD_GATEWAY, error).into_parts();
                    let tap = ProxyTapBody::with_handlers(
                        body,
                        failed_config,
                        telemetry_permit.take(),
                        reservation,
                        |_, _| Vec::new(),
                        move |_| reported_usage,
                    );
                    return Response::from_parts(parts, http::boxed(tap));
                }
                Err(error) => {
                    reservation.finish(
                        AttemptOutcome::local_provider(
                            Some(StatusCode::BAD_GATEWAY.as_u16() as i32),
                            conversion_error,
                            &error,
                            Some(t_stream_ms),
                        ),
                        &state.metrics,
                    );
                    trace_attempt(
                        &routing_trace,
                        resolved,
                        Some(StatusCode::BAD_GATEWAY.as_u16() as i32),
                        Some(conversion_error),
                        attempt_start.elapsed().as_millis() as i64,
                    );
                    exclusions.note_attempt(resolved);
                    exclusions.avoid_endpoint(resolved.endpoint.id);
                    last_failure = Some(AttemptFailure::new(
                        resolved,
                        StatusCode::BAD_GATEWAY,
                        conversion_error,
                        error.clone(),
                    ));
                    if has_remaining_candidate(&plan.attempts, index + 1, &exclusions) {
                        state.metrics.record_failover(FailoverKind::Endpoint);
                        continue;
                    }
                    submit_err(
                        &mut telemetry_permit,
                        StatusCode::BAD_GATEWAY,
                        conversion_error,
                        error.clone(),
                        Some(resolved.provider.id),
                        Some(resolved.endpoint.id),
                        Some(resolved.key.id),
                        Some(model_name.clone()),
                    );
                    record_request_metric(
                        Some(StatusCode::BAD_GATEWAY.as_u16() as i32),
                        Some(conversion_error),
                    );
                    return proxy_error(api_format, StatusCode::BAD_GATEWAY, error);
                }
            };
            resp_parts.headers.insert(
                CONTENT_TYPE,
                hyper::header::HeaderValue::from_static("application/json; charset=utf-8"),
            );
            if let Ok(length) = hyper::header::HeaderValue::from_str(&converted.len().to_string()) {
                resp_parts.headers.insert(CONTENT_LENGTH, length);
            }
            let tap = ProxyTapBody::with_handlers(
                Full::new(converted),
                tap_config,
                telemetry_permit.take(),
                reservation,
                |_, _| Vec::new(),
                move |_| reported_usage,
            );
            return Response::from_parts(resp_parts, http::boxed(tap));
        }

        let tap = ProxyTapBody::new(body, tap_config, telemetry_permit.take(), reservation);
        return Response::from_parts(resp_parts, http::boxed(tap));
    }

    let failure = last_failure.unwrap_or_else(|| AttemptFailure {
        provider_id: None,
        endpoint_id: None,
        upstream_key_id: None,
        status: StatusCode::SERVICE_UNAVAILABLE,
        error_type: "upstream_retry_exhausted",
        error_message: "no available upstream targets after retries".to_string(),
    });

    submit_err(
        &mut telemetry_permit,
        failure.status,
        failure.error_type,
        failure.error_message.clone(),
        failure.provider_id,
        failure.endpoint_id,
        failure.upstream_key_id,
        Some(model_name.clone()),
    );
    record_request_metric(
        Some(failure.status.as_u16() as i32),
        Some(failure.error_type),
    );
    retry_error_response(
        api_format,
        failure.status,
        failure.error_message,
        plan_retry_at(&state, &plan),
    )
}

/// Keep Codex quota deadlines inside the probe window, including the key
/// health deferral that earlier blocked routing for the full retry-after.
pub(crate) fn clamp_codex_quota_block(
    state: &SharedState,
    provider_type: &str,
    key_id: i64,
    now_ms: i64,
) {
    if provider_type != crate::codex_oauth::PROVIDER_TYPE {
        return;
    }
    let Some(until) = state.quota.snapshot(key_id, now_ms).cooldown_until_ms else {
        return;
    };
    let capped =
        crate::codex_oauth::cap_quota_block(now_ms, until, state.config.codex_quota_block_cap_ms);
    state.quota.clamp_cooldown(key_id, capped);
    state.upstream_key_health.clamp_open_until(key_id, capped);
}

fn plan_retry_at(state: &SharedState, plan: &UpstreamPlan) -> Option<i64> {
    let now = util::now_ms();
    plan.attempts
        .iter()
        .map(|target| {
            let quota = state.quota.snapshot(target.key.id, now);
            [
                state
                    .endpoint_health
                    .snapshot(target.endpoint.id, now)
                    .open_until_ms,
                state
                    .upstream_key_health
                    .snapshot(target.key.id, now)
                    .open_until_ms,
                state
                    .provider_runtime
                    .snapshot(&target.provider, now)
                    .open_until_ms,
                quota.cooldown_until_ms,
                quota.blocked_until_ms(),
                Some(now),
            ]
            .into_iter()
            .flatten()
            .max()
            .unwrap_or(now)
        })
        .min()
        .filter(|until| *until > now)
}

fn add_retry_after(headers: &mut HeaderMap, retry_at_ms: Option<i64>) {
    let now = util::now_ms();
    let seconds = retry_at_ms
        .map(|until| until.saturating_sub(now).saturating_add(999) / 1_000)
        .unwrap_or(1)
        .max(1);
    let upstream_seconds = crate::resilience::retry_after_ms(headers, now)
        .unwrap_or(0)
        .saturating_add(999)
        / 1_000;
    if let Ok(value) = HeaderValue::from_str(&seconds.max(upstream_seconds).to_string()) {
        headers.insert(hyper::header::RETRY_AFTER, value);
    }
}

fn retry_error_response(
    api_format: ApiFormat,
    status: StatusCode,
    message: String,
    retry_at_ms: Option<i64>,
) -> HttpResponse {
    let mut response = proxy_error(api_format, status, message);
    add_retry_after(response.headers_mut(), retry_at_ms);
    response
}

fn should_inject_include_usage(
    api_format: ApiFormat,
    info: &OpenAiRequestInfo,
    provider_supports: bool,
    inject_enabled: bool,
) -> bool {
    if !inject_enabled || !provider_supports {
        return false;
    }
    match api_format {
        ApiFormat::ChatCompletions => info.stream,
        ApiFormat::Responses | ApiFormat::AnthropicMessages | ApiFormat::Gemini => false,
    }
}

fn rewrite_model_name(body: &[u8], new_model: &str) -> Result<Bytes, String> {
    if let Some(rewritten) = rewrite_root_string_field(body, b"model", new_model) {
        return Ok(rewritten);
    }
    let borrowed: std::collections::BTreeMap<String, &serde_json::value::RawValue> =
        serde_json::from_slice(body).map_err(|e| {
            if serde_json::from_slice::<serde::de::IgnoredAny>(body).is_ok() {
                "invalid json object".to_string()
            } else {
                format!("invalid json: {e}")
            }
        })?;
    let mut root: std::collections::BTreeMap<
        String,
        std::borrow::Cow<'_, serde_json::value::RawValue>,
    > = borrowed
        .into_iter()
        .map(|(k, v)| (k, std::borrow::Cow::Borrowed(v)))
        .collect();
    let model_raw = serde_json::value::to_raw_value(new_model)
        .map_err(|e| format!("json encode failed: {e}"))?;
    root.insert("model".to_string(), std::borrow::Cow::Owned(model_raw));
    let mut out = Vec::with_capacity(body.len() + new_model.len() + 16);
    serde_json::to_writer(&mut out, &root).map_err(|e| format!("json encode failed: {e}"))?;
    Ok(Bytes::from(out))
}

#[derive(Debug)]
pub(crate) enum UpstreamDispatchError {
    Request(String),
    Timeout,
}

#[derive(Clone)]
struct UpstreamHeadersReceivedAt(Instant);

pub(crate) fn upstream_response_elapsed_ms<B>(response: &Response<B>, start: Instant) -> i64 {
    response
        .extensions()
        .get::<UpstreamHeadersReceivedAt>()
        .map_or_else(Instant::now, |received| received.0)
        .saturating_duration_since(start)
        .as_millis() as i64
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch_upstream_request_with_timeout(
    state: &SharedState,
    request_method: &Method,
    request_version: hyper::Version,
    request_headers: &hyper::HeaderMap,
    body: &Bytes,
    uri: Uri,
    timeout: std::time::Duration,
    provider_proxy: Option<&str>,
) -> Result<Response<ReplayIncomingBody>, UpstreamDispatchError> {
    let deadline = time::Instant::now() + timeout;
    let mut headers = request_headers.clone();
    // This boundary covers HTTP, the WS-to-HTTP bridge, and auth/recovery retries.
    // Use final headers so provider overrides cannot reintroduce the Lite conflict.
    let body = if request_method == Method::POST && uri.path().ends_with("/responses") {
        let body = crate::responses_ids::normalize_http_body(&mut headers, body);
        crate::responses_lite::normalize_http_body(&mut headers, &body)
            .map_err(UpstreamDispatchError::Request)?
    } else {
        body.slice(..)
    };
    #[derive(serde::Deserialize)]
    struct StreamRequest {
        #[serde(default)]
        stream: bool,
    }
    let expects_stream = serde_json::from_slice::<StreamRequest>(&body)
        .is_ok_and(|request| request.stream)
        || (uri.path().contains(":streamGenerateContent")
            && crate::gemini::is_sse_query(uri.query()));
    let mut upstream_req = Request::new(Full::new(body));
    *upstream_req.method_mut() = request_method.clone();
    *upstream_req.uri_mut() = uri;
    *upstream_req.version_mut() = request_version;
    *upstream_req.headers_mut() = headers;

    let global_proxy = state.runtime_settings.outbound_proxy_url();
    let effective_proxy =
        crate::upstream::resolve_effective_proxy(provider_proxy, global_proxy.as_deref());
    let mut response = time::timeout_at(
        deadline,
        state
            .upstream
            .request_with_proxy(upstream_req, effective_proxy),
    )
    .await
    .map_err(|_| UpstreamDispatchError::Timeout)?
    .map_err(UpstreamDispatchError::Request)?
    .map(ReplayIncomingBody::new);
    response
        .extensions_mut()
        .insert(UpstreamHeadersReceivedAt(Instant::now()));
    sanitize_hop_headers(response.headers_mut());
    let declared_sse = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"));
    // Some compatible upstreams omit/mislabel Content-Type even though the wire body is SSE.
    // Only inspect successful streaming requests, and replay every frame unchanged.
    let is_sse = declared_sse
        || (expects_stream
            && response.status().is_success()
            && time::timeout_at(deadline, sniff_sse(response.body_mut()))
                .await
                .map_err(|_| UpstreamDispatchError::Timeout)?);
    if is_sse {
        response.headers_mut().insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream; charset=utf-8"),
        );
    }
    Ok(response)
}

/// None means the prefix is still ambiguous (e.g. a split `data:` field).
fn sse_prefix(prefix: &[u8]) -> Option<bool> {
    let start = prefix
        .iter()
        .position(|byte| !matches!(byte, b'\r' | b'\n'))
        .unwrap_or(prefix.len());
    let prefix = &prefix[start..];
    if prefix.starts_with(b":") {
        return Some(true);
    }
    let fields: [&[u8]; 4] = [b"data:", b"event:", b"id:", b"retry:"];
    if fields.iter().any(|field| prefix.starts_with(field)) {
        return Some(true);
    }
    if fields.iter().any(|field| field.starts_with(prefix)) {
        return None;
    }
    Some(false)
}

async fn sniff_sse(body: &mut ReplayIncomingBody) -> bool {
    const MAX_PREFIX_BYTES: usize = 64;
    let mut prefix = Vec::with_capacity(MAX_PREFIX_BYTES);
    // Bound frames as well as bytes so empty frames cannot build an unbounded queue.
    for _ in 0..MAX_PREFIX_BYTES {
        match body.inner.frame().await {
            Some(Ok(frame)) => {
                let has_data = if let Some(data) = frame.data_ref() {
                    prefix.extend_from_slice(
                        &data[..data.len().min(MAX_PREFIX_BYTES - prefix.len())],
                    );
                    true
                } else {
                    false
                };
                body.buffered.push_back(frame);
                if let Some(is_sse) = sse_prefix(&prefix) {
                    return is_sse;
                }
                if !has_data || prefix.len() == MAX_PREFIX_BYTES {
                    break;
                }
            }
            Some(Err(error)) => {
                body.buffered_error = Some(error);
                break;
            }
            None => break,
        }
    }
    false
}

pub(crate) fn dispatch_error_to_http(
    error: UpstreamDispatchError,
    state: &SharedState,
) -> (StatusCode, &'static str, String) {
    match error {
        UpstreamDispatchError::Request(message) => {
            (StatusCode::BAD_GATEWAY, "upstream_request_error", message)
        }
        UpstreamDispatchError::Timeout => (
            StatusCode::GATEWAY_TIMEOUT,
            "upstream_timeout",
            format!(
                "upstream request timeout after {:?}",
                state.config.upstream_request_timeout
            ),
        ),
    }
}

fn supports_count_tokens(protocol: ProtocolPlan, base_url: &str, enabled_uris: &[Uri]) -> bool {
    match protocol.upstream_api_format {
        ApiFormat::AnthropicMessages | ApiFormat::Gemini => true,
        ApiFormat::Responses => {
            upstream_url::build_upstream_uri(base_url, "/responses/input_tokens").is_ok_and(|uri| {
                uri == "https://api.openai.com/v1/responses/input_tokens"
                    || enabled_uris.contains(&uri)
            })
        }
        ApiFormat::ChatCompletions => false,
    }
}

async fn count_gemini_tokens<'a>(
    state: &SharedState,
    request: &hyper::http::request::Parts,
    body: &Bytes,
    attempts: &'a [ResolvedUpstream],
    trace: &SharedRoutingTrace,
) -> Result<(Bytes, Option<u64>, &'a ResolvedUpstream), AttemptFailure> {
    let mut budget = crate::resilience::AttemptBudget::new(state.config.upstream_request_timeout);
    let mut last_failure = None;
    let override_context = RequestOverrideContext::new();
    for upstream in attempts {
        if !budget.provider_available(upstream.provider.id, upstream.provider.max_attempts) {
            continue;
        }
        if !budget.begin().await {
            break;
        }
        let start = Instant::now();
        let timeout = budget
            .remaining()
            .min(provider_timeout(&upstream.provider, state));
        let result = time::timeout(
            timeout,
            count_gemini_on_upstream(state, request, body, upstream, &override_context, timeout),
        )
        .await
        .unwrap_or_else(|_| {
            Err(dispatch_error_to_http(
                UpstreamDispatchError::Timeout,
                state,
            ))
        });
        trace.lock().attempts_sent += 1;
        budget.note_send(upstream.provider.id);
        let (status, error_type, message) = match result {
            Ok((resp_body, total_tokens)) => {
                trace_attempt(
                    trace,
                    upstream,
                    Some(200),
                    None,
                    start.elapsed().as_millis() as i64,
                );
                return Ok((resp_body, total_tokens, upstream));
            }
            Err(failure) => failure,
        };
        trace_attempt(
            trace,
            upstream,
            Some(status.as_u16() as i32),
            Some(error_type),
            start.elapsed().as_millis() as i64,
        );
        last_failure = Some(AttemptFailure::new(upstream, status, error_type, message));
        if !should_retry_response_status(status.as_u16() as i32) {
            break;
        }
    }
    Err(last_failure.unwrap_or_else(|| AttemptFailure {
        provider_id: None,
        endpoint_id: None,
        upstream_key_id: None,
        status: StatusCode::SERVICE_UNAVAILABLE,
        error_type: "count_tokens_budget_exhausted",
        error_message: "upstream countTokens attempt budget exhausted".into(),
    }))
}

async fn count_gemini_on_upstream(
    state: &SharedState,
    request: &hyper::http::request::Parts,
    body: &Bytes,
    upstream: &ResolvedUpstream,
    override_context: &RequestOverrideContext,
    timeout: std::time::Duration,
) -> Result<(Bytes, Option<u64>), (StatusCode, &'static str, String)> {
    let protocol = upstream.protocol;
    let overrides = &upstream.provider.request_overrides;
    let override_error = |message| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "request_override_failed",
            message,
        )
    };
    let outgoing = overrides
        .apply_body(body.slice(..), ApiFormat::Gemini, override_context)
        .map_err(override_error)?;
    let path = upstream_path_and_query_for_model(
        request.uri.path_and_query(),
        protocol,
        ProxyOperation::CountTokens,
        &upstream.upstream_model,
        false,
    );
    let uri = build_upstream_uri_for(
        ApiFormat::Gemini,
        &upstream.endpoint.base_url,
        path.as_ref(),
    )
    .map_err(|message| (StatusCode::BAD_GATEWAY, "invalid_upstream_uri", message))?;
    let mut headers = build_upstream_headers_for(
        protocol,
        &request.headers,
        outgoing.len(),
        &upstream.key.secret,
    );
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    overrides
        .apply_headers(&mut headers, ApiFormat::Gemini, override_context)
        .map_err(override_error)?;
    let response = dispatch_upstream_request_with_timeout(
        state,
        &request.method,
        request.version,
        &headers,
        &outgoing,
        uri,
        timeout,
        upstream.provider.proxy_url.as_deref(),
    )
    .await
    .map_err(|error| dispatch_error_to_http(error, state))?;
    let (parts, incoming) = response.into_parts();
    let collected = Limited::new(incoming, state.config.max_request_bytes)
        .collect()
        .await
        .map_err(|error| {
            (
                StatusCode::BAD_GATEWAY,
                "count_tokens_response_failed",
                error.to_string(),
            )
        })?
        .to_bytes();
    if !parts.status.is_success() {
        return Err(count_upstream_error(parts.status, &collected));
    }
    let parsed = serde_json::from_slice::<Value>(&collected).map_err(|error| {
        (
            StatusCode::BAD_GATEWAY,
            "count_tokens_response_failed",
            format!("invalid upstream countTokens json: {error}"),
        )
    })?;
    let total_tokens = parsed.get("totalTokens").and_then(Value::as_u64);
    Ok((collected, total_tokens))
}

async fn count_messages_tokens<'a>(
    state: &SharedState,
    request: &hyper::http::request::Parts,
    body: &Bytes,
    attempts: &'a [ResolvedUpstream],
    trace: &SharedRoutingTrace,
) -> Result<(u64, Option<&'a ResolvedUpstream>), AttemptFailure> {
    let mut budget = crate::resilience::AttemptBudget::new(state.config.upstream_request_timeout);
    let mut unsupported_endpoints = HashSet::new();
    let mut last_failure = None;
    let override_context = RequestOverrideContext::new();
    for upstream in attempts {
        if unsupported_endpoints.contains(&upstream.endpoint.id) {
            continue;
        }
        if !budget.provider_available(upstream.provider.id, upstream.provider.max_attempts) {
            continue;
        }
        if !budget.begin().await {
            break;
        }
        let start = Instant::now();
        let timeout = budget
            .remaining()
            .min(provider_timeout(&upstream.provider, state));
        let result = time::timeout(
            timeout,
            count_on_upstream(state, request, body, upstream, &override_context, timeout),
        )
        .await
        .unwrap_or_else(|_| {
            Err(dispatch_error_to_http(
                UpstreamDispatchError::Timeout,
                state,
            ))
        });
        trace.lock().attempts_sent += 1;
        budget.note_send(upstream.provider.id);
        let (status, error_type, message) = match result {
            Ok(input_tokens) => {
                trace_attempt(
                    trace,
                    upstream,
                    Some(200),
                    None,
                    start.elapsed().as_millis() as i64,
                );
                return Ok((input_tokens, Some(upstream)));
            }
            Err(failure) => failure,
        };
        trace_attempt(
            trace,
            upstream,
            Some(status.as_u16() as i32),
            Some(error_type),
            start.elapsed().as_millis() as i64,
        );
        if error_type == "count_tokens_unsupported" {
            unsupported_endpoints.insert(upstream.endpoint.id);
        } else {
            last_failure = Some(AttemptFailure::new(upstream, status, error_type, message));
        }
    }
    if let Some(failure) = last_failure {
        return Err(failure);
    }
    if let Some(untried) = attempts
        .iter()
        .find(|route| !unsupported_endpoints.contains(&route.endpoint.id))
    {
        return Err(AttemptFailure::new(
            untried,
            StatusCode::SERVICE_UNAVAILABLE,
            "count_tokens_budget_exhausted",
            "upstream count_tokens attempt budget exhausted".into(),
        ));
    }
    let input_tokens = crate::messages_via_chat::estimate_messages_input_tokens(body)
        .and_then(|count| u64::try_from(count).ok())
        .unwrap_or_else(|| (body.len() / 4).max(1) as u64);
    Ok((input_tokens, None))
}

async fn count_on_upstream(
    state: &SharedState,
    request: &hyper::http::request::Parts,
    body: &Bytes,
    upstream: &ResolvedUpstream,
    override_context: &RequestOverrideContext,
    timeout: std::time::Duration,
) -> Result<u64, (StatusCode, &'static str, String)> {
    let protocol = upstream.protocol;
    let outgoing = if protocol.upstream_api_format == ApiFormat::Responses {
        messages_count_to_responses(body, &upstream.upstream_model).map(|converted| converted.body)
    } else {
        rewrite_model_name(body, &upstream.upstream_model)
    }
    .map_err(|message| {
        (
            StatusCode::BAD_REQUEST,
            "count_tokens_request_failed",
            message,
        )
    })?;
    let overrides = &upstream.provider.request_overrides;
    let override_error = |message| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "request_override_failed",
            message,
        )
    };
    let outgoing = overrides
        .apply_body(outgoing, protocol.upstream_api_format, override_context)
        .map_err(override_error)?;
    let path = upstream_path_and_query(
        request.uri.path_and_query(),
        protocol,
        ProxyOperation::CountTokens,
    );
    let uri = build_upstream_uri(&upstream.endpoint.base_url, path.as_ref())
        .map_err(|message| (StatusCode::BAD_GATEWAY, "invalid_upstream_uri", message))?;
    let mut headers = build_upstream_headers_for(
        protocol,
        &request.headers,
        outgoing.len(),
        &upstream.key.secret,
    );
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    overrides
        .apply_headers(&mut headers, protocol.upstream_api_format, override_context)
        .map_err(override_error)?;
    let response = dispatch_upstream_request_with_timeout(
        state,
        &request.method,
        request.version,
        &headers,
        &outgoing,
        uri,
        timeout,
        upstream.provider.proxy_url.as_deref(),
    )
    .await
    .map_err(|error| dispatch_error_to_http(error, state))?;
    let (parts, incoming) = response.into_parts();
    let collected = Limited::new(incoming, state.config.max_request_bytes)
        .collect()
        .await
        .map_err(|error| {
            (
                StatusCode::BAD_GATEWAY,
                "count_tokens_response_failed",
                error.to_string(),
            )
        })?
        .to_bytes();
    if !parts.status.is_success() {
        return Err(count_upstream_error(parts.status, &collected));
    }
    serde_json::from_slice::<Value>(&collected)
        .ok()
        .and_then(|value| value["input_tokens"].as_u64())
        .ok_or_else(|| {
            (
                StatusCode::BAD_GATEWAY,
                "count_tokens_response_failed",
                "upstream count_tokens response must contain a nonnegative integer input_tokens"
                    .into(),
            )
        })
}

fn count_upstream_error(status: StatusCode, body: &[u8]) -> (StatusCode, &'static str, String) {
    let value = serde_json::from_slice::<Value>(body).unwrap_or(Value::Null);
    let error = value.get("error").unwrap_or(&value);
    let code = error["code"].as_str().unwrap_or_default();
    let kind = error["type"].as_str().unwrap_or_default();
    let message = error["message"].as_str().or_else(|| error.as_str());
    let direct_message = message
        .or_else(|| std::str::from_utf8(body).ok())
        .unwrap_or_default();
    let lower = direct_message.trim().to_ascii_lowercase();
    let model_error = [code, kind].iter().any(|value| {
        matches!(
            *value,
            "model_not_found" | "invalid_model" | "unsupported_model" | "model_not_supported"
        )
    });
    let unsupported = !model_error
        && (matches!(
            status,
            StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED
        ) || (matches!(status, StatusCode::NOT_FOUND | StatusCode::BAD_REQUEST)
            && ([code, kind].iter().any(|value| {
                matches!(
                    *value,
                    "unsupported_endpoint"
                        | "endpoint_not_found"
                        | "unknown_endpoint"
                        | "route_not_found"
                        | "count_tokens_unsupported"
                )
            }) || lower == "404 page not found"
                || lower == "unknown route"
                || (lower.contains("/responses/input_tokens")
                    || lower.contains("/messages/count_tokens"))
                    && (lower.starts_with("cannot post ") || lower.starts_with("no route for ")))));
    let diagnostic = if unsupported {
        "count_tokens_unsupported"
    } else if model_error {
        "model_not_found"
    } else {
        "upstream_count_tokens_error"
    };
    let message = message
        .map(str::to_owned)
        .unwrap_or_else(|| format!("upstream count_tokens returned HTTP {status}"));
    let status = if status.is_client_error() || status.is_server_error() {
        status
    } else {
        StatusCode::BAD_GATEWAY
    };
    (status, diagnostic, message)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConversionMode {
    ResponsesViaChat,
    MessagesViaChat,
    MessagesViaResponses,
}

impl ConversionMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::ResponsesViaChat => "responses_via_chat",
            Self::MessagesViaChat => "messages_via_chat",
            Self::MessagesViaResponses => "messages_via_responses",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProtocolPlan {
    client_api_format: ApiFormat,
    upstream_api_format: ApiFormat,
    conversion: Option<ConversionMode>,
}

impl ProtocolPlan {
    fn native(api_format: ApiFormat) -> Self {
        Self {
            client_api_format: api_format,
            upstream_api_format: api_format,
            conversion: None,
        }
    }

    fn responses_via_chat() -> Self {
        Self {
            client_api_format: ApiFormat::Responses,
            upstream_api_format: ApiFormat::ChatCompletions,
            conversion: Some(ConversionMode::ResponsesViaChat),
        }
    }

    fn messages_via_chat() -> Self {
        Self {
            client_api_format: ApiFormat::AnthropicMessages,
            upstream_api_format: ApiFormat::ChatCompletions,
            conversion: Some(ConversionMode::MessagesViaChat),
        }
    }

    fn messages_via_responses() -> Self {
        Self {
            client_api_format: ApiFormat::AnthropicMessages,
            upstream_api_format: ApiFormat::Responses,
            conversion: Some(ConversionMode::MessagesViaResponses),
        }
    }

    fn is_responses_via_chat(self) -> bool {
        self.conversion == Some(ConversionMode::ResponsesViaChat)
    }

    fn is_messages_conversion(self) -> bool {
        matches!(
            self.conversion,
            Some(ConversionMode::MessagesViaChat | ConversionMode::MessagesViaResponses)
        )
    }

    fn conversion_name(self) -> Option<&'static str> {
        self.conversion.map(ConversionMode::as_str)
    }
}

fn provider_protocol_plan(
    snap: &UpstreamSnapshot,
    provider: &UpstreamProvider,
    client_api_format: ApiFormat,
    upstream_model: &str,
    allow_responses_via_chat: bool,
) -> Option<ProtocolPlan> {
    match (provider.provider_type.as_str(), client_api_format) {
        ("openai", ApiFormat::ChatCompletions | ApiFormat::Responses) => {
            Some(ProtocolPlan::native(client_api_format))
        }
        ("openai_compatible", ApiFormat::ChatCompletions) => {
            Some(ProtocolPlan::native(ApiFormat::ChatCompletions))
        }
        ("openai_compatible", ApiFormat::Responses)
            if allow_responses_via_chat
                && snap
                    .provider_model_state(provider.id, upstream_model)
                    .map(|state| state.is_active() && state.responses_via_chat_enabled)
                    .unwrap_or(false) =>
        {
            Some(ProtocolPlan::responses_via_chat())
        }
        ("openai_compatible", ApiFormat::AnthropicMessages)
            if snap
                .provider_model_state(provider.id, upstream_model)
                .map(|state| state.is_active() && state.messages_via_chat_enabled)
                .unwrap_or(false) =>
        {
            Some(ProtocolPlan::messages_via_chat())
        }
        ("openai_compatible_responses", ApiFormat::Responses) => {
            Some(ProtocolPlan::native(ApiFormat::Responses))
        }
        ("openai" | "openai_compatible_responses", ApiFormat::AnthropicMessages)
            if snap
                .provider_model_state(provider.id, upstream_model)
                .is_some_and(|state| state.is_active() && state.messages_via_responses_enabled) =>
        {
            Some(ProtocolPlan::messages_via_responses())
        }
        ("anthropic", ApiFormat::AnthropicMessages) => {
            Some(ProtocolPlan::native(ApiFormat::AnthropicMessages))
        }
        (crate::gemini::PROVIDER_TYPE, ApiFormat::Gemini) => {
            Some(ProtocolPlan::native(ApiFormat::Gemini))
        }
        (crate::codex_oauth::PROVIDER_TYPE, ApiFormat::Responses) => {
            Some(ProtocolPlan::native(ApiFormat::Responses))
        }
        _ => None,
    }
}

#[derive(Clone)]
pub(crate) struct ResolvedUpstream {
    pub(crate) upstream_model: String,
    pub(crate) provider: crate::types::UpstreamProvider,
    pub(crate) endpoint: crate::types::UpstreamEndpoint,
    pub(crate) key: crate::types::UpstreamKey,
    pub(crate) price: Option<PriceVersion>,
    protocol: ProtocolPlan,
}

#[derive(Default)]
struct AttemptExclusions {
    attempted_targets: HashSet<(i64, i64, String)>,
    provider_models: HashSet<(i64, String)>,
    endpoint_ids: HashSet<i64>,
    endpoint_models: HashSet<(i64, String)>,
    key_ids: HashSet<i64>,
    key_models: HashSet<(i64, String)>,
}

impl AttemptExclusions {
    fn should_skip(&self, resolved: &ResolvedUpstream) -> bool {
        self.endpoint_ids.contains(&resolved.endpoint.id)
            || self.key_ids.contains(&resolved.key.id)
            || self
                .provider_models
                .contains(&(resolved.provider.id, resolved.upstream_model.clone()))
            || self
                .endpoint_models
                .contains(&(resolved.endpoint.id, resolved.upstream_model.clone()))
            || self
                .key_models
                .contains(&(resolved.key.id, resolved.upstream_model.clone()))
            || self.attempted_targets.contains(&(
                resolved.key.id,
                resolved.endpoint.id,
                resolved.upstream_model.clone(),
            ))
    }

    fn note_attempt(&mut self, resolved: &ResolvedUpstream) {
        self.attempted_targets.insert((
            resolved.key.id,
            resolved.endpoint.id,
            resolved.upstream_model.clone(),
        ));
    }

    fn avoid_endpoint(&mut self, endpoint_id: i64) {
        self.endpoint_ids.insert(endpoint_id);
    }

    fn avoid_endpoint_model(&mut self, endpoint_id: i64, upstream_model: &str) {
        self.endpoint_models
            .insert((endpoint_id, upstream_model.to_string()));
    }

    fn avoid_provider_model(&mut self, provider_id: i64, upstream_model: &str) {
        self.provider_models
            .insert((provider_id, upstream_model.to_string()));
    }

    fn avoid_key(&mut self, key_id: i64) {
        self.key_ids.insert(key_id);
    }

    fn avoid_key_model(&mut self, key_id: i64, upstream_model: &str) {
        self.key_models.insert((key_id, upstream_model.to_string()));
    }
}

fn has_same_provider_model_fallback(
    attempts: &[ResolvedUpstream],
    start_index: usize,
    resolved: &ResolvedUpstream,
    model_fallback: bool,
) -> bool {
    model_fallback
        && attempts[start_index..].iter().any(|candidate| {
            candidate.provider.id == resolved.provider.id
                && candidate.upstream_model != resolved.upstream_model
        })
}

struct AttemptFailure {
    provider_id: Option<i64>,
    endpoint_id: Option<i64>,
    upstream_key_id: Option<i64>,
    status: StatusCode,
    error_type: &'static str,
    error_message: String,
}

#[derive(Clone, Debug, Serialize)]
struct RouteCandidateTrace {
    provider_id: i64,
    upstream_model: String,
    priority: i32,
    weight: i32,
    attempt_budget: i32,
    upstream_api_format: &'static str,
    conversion_mode: Option<&'static str>,
}

#[derive(Clone, Debug, Serialize)]
struct RouteRejection {
    provider_id: Option<i64>,
    upstream_model: String,
    stage: &'static str,
    code: &'static str,
    message: String,
}

#[derive(Clone, Debug, Default)]
struct RouteDiagnostics {
    candidates: Vec<RouteCandidateTrace>,
    rejections: Vec<RouteRejection>,
}

impl RouteDiagnostics {
    fn reject(
        &mut self,
        provider_id: Option<i64>,
        upstream_model: &str,
        stage: &'static str,
        code: &'static str,
        message: impl Into<String>,
    ) {
        if self.rejections.len() >= 100 {
            return;
        }
        self.rejections.push(RouteRejection {
            provider_id,
            upstream_model: upstream_model.to_string(),
            stage,
            code,
            message: message.into(),
        });
    }

    fn public_reason_counts(&self, resolution_code: &'static str) -> Vec<Value> {
        let mut counts = BTreeMap::new();
        for rejection in &self.rejections {
            let is_decisive = match resolution_code {
                "model_disabled" => rejection.stage == "model_policy",
                "model_protocol_unsupported" => rejection.stage == "protocol",
                "model_not_authorized" => rejection.stage == "authorization",
                "model_route_unavailable" => rejection.stage == "model_route",
                "model_not_found" | "model_not_available" => rejection.stage == "model_inventory",
                "no_enabled_upstream_provider" => rejection.code == "provider_disabled",
                "no_upstream_key_for_model" => matches!(
                    rejection.code,
                    "no_upstream_key_for_model" | "no_enabled_upstream_key"
                ),
                "no_enabled_upstream_endpoint" => rejection.code == "no_enabled_upstream_endpoint",
                "all_upstreams_temporarily_unavailable" => rejection.stage == "runtime",
                _ => rejection.code == resolution_code,
            };
            if is_decisive {
                *counts.entry(rejection.code).or_default() += 1;
            }
        }
        if counts.is_empty() {
            counts.insert(resolution_code, 1usize);
        }
        counts
            .into_iter()
            .map(|(code, count)| serde_json::json!({ "code": code, "count": count }))
            .collect()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RouteResolutionError {
    pub(crate) status: StatusCode,
    pub(crate) error_type: &'static str,
    pub(crate) code: &'static str,
    pub(crate) message: String,
    diagnostics: Box<RouteDiagnostics>,
    retry_at_ms: Option<i64>,
}

impl RouteResolutionError {
    fn new(
        status: StatusCode,
        error_type: &'static str,
        code: &'static str,
        message: impl Into<String>,
        diagnostics: RouteDiagnostics,
    ) -> Self {
        Self {
            status,
            error_type,
            code,
            message: message.into(),
            diagnostics: Box::new(diagnostics),
            retry_at_ms: None,
        }
    }
}

#[derive(Default, Serialize)]
struct RoutingTrace {
    model_route: Option<Value>,
    authorized_provider_ids: Vec<i64>,
    authorized_groups: Vec<Value>,
    affinity: Option<Value>,
    candidates: Vec<Value>,
    rejections: Vec<Value>,
    attempts: Vec<Value>,
    provider_switches: usize,
    attempt_limit: usize,
    attempts_sent: usize,
    backoff_ms: i64,
    conversion: Option<Value>,
    encrypted_content_recovery: crate::encrypted_content::RecoveryTrace,
    terminal: Option<Value>,
}

type SharedRoutingTrace = std::sync::Arc<parking_lot::Mutex<RoutingTrace>>;

fn apply_route_diagnostics(trace: &SharedRoutingTrace, diagnostics: &RouteDiagnostics) {
    let mut trace = trace.lock();
    trace.candidates = diagnostics
        .candidates
        .iter()
        .map(|candidate| serde_json::json!(candidate))
        .collect();
    trace.rejections = diagnostics
        .rejections
        .iter()
        .map(|rejection| serde_json::json!(rejection))
        .collect();
}

fn route_resolution_error_response(
    error: &RouteResolutionError,
    model: &str,
    api_format: ApiFormat,
) -> HttpResponse {
    let mut response = if api_format == ApiFormat::AnthropicMessages {
        http::anthropic_error(
            error.status,
            anthropic_error_type(error.status),
            error.message.clone(),
        )
    } else if api_format == ApiFormat::Gemini {
        http::gemini_error(error.status, error.message.clone())
    } else {
        http::json(
            error.status,
            &serde_json::json!({
                "error": {
                    "message": error.message,
                    "type": error.error_type,
                    "code": error.code,
                    "details": {
                        "retry_at_ms": error.retry_at_ms,
                        "model": model,
                        "client_api_format": api_format_name(api_format),
                        "reasons": error.diagnostics.public_reason_counts(error.code),
                    }
                }
            }),
        )
    };
    if error.code == "all_upstreams_temporarily_unavailable" {
        let seconds = error
            .retry_at_ms
            .map(|until| until.saturating_sub(util::now_ms()).saturating_add(999) / 1_000)
            .unwrap_or(1)
            .max(1);
        if let Ok(value) = HeaderValue::from_str(&seconds.to_string()) {
            response
                .headers_mut()
                .insert(hyper::header::RETRY_AFTER, value);
        }
    }
    response
}

fn routing_trace_value(trace: &SharedRoutingTrace) -> Value {
    serde_json::to_value(&*trace.lock()).unwrap_or(Value::Null)
}

fn trace_attempt(
    trace: &SharedRoutingTrace,
    resolved: &ResolvedUpstream,
    status: Option<i32>,
    error_type: Option<&str>,
    duration_ms: i64,
) {
    let mut trace = trace.lock();
    if trace.attempts.len() >= 40 {
        return;
    }
    trace.attempts.push(serde_json::json!({
        "provider_id": resolved.provider.id,
        "endpoint_id": resolved.endpoint.id,
        "upstream_key_id": resolved.key.id,
        "upstream_model": resolved.upstream_model,
        "upstream_api_format": api_format_name(resolved.protocol.upstream_api_format),
        "conversion_mode": resolved.protocol.conversion_name(),
        "status": status,
        "error_type": error_type,
        "duration_ms": duration_ms,
    }));
}

impl AttemptFailure {
    fn new(
        resolved: &ResolvedUpstream,
        status: StatusCode,
        error_type: &'static str,
        error_message: String,
    ) -> Self {
        Self {
            provider_id: Some(resolved.provider.id),
            endpoint_id: Some(resolved.endpoint.id),
            upstream_key_id: Some(resolved.key.id),
            status,
            error_type,
            error_message,
        }
    }
}

pub(crate) struct UpstreamPlan {
    pub sticky: bool,
    pub model_fallback: bool,
    pub(crate) route_policy: Option<Value>,
    pub(crate) runtime: crate::runtime_settings::RuntimeSettingsSnapshot,
    pub(crate) attempts: Vec<ResolvedUpstream>,
    pub(crate) transient_spill_provider_ids: HashSet<i64>,
    diagnostics: RouteDiagnostics,
}

fn provider_binds_key_affinity(provider: &UpstreamProvider) -> bool {
    provider.key_selection_strategy == "sticky_round_robin"
}

impl UpstreamPlan {
    fn prefer_target(&mut self, binding: AffinityBinding) -> bool {
        let matches_attempt = |attempt: &ResolvedUpstream| {
            let bound_key = if provider_binds_key_affinity(&attempt.provider) {
                binding.upstream_key_id
            } else {
                None
            };
            attempt.provider.id == binding.provider_id
                && bound_key.is_none_or(|key_id| attempt.key.id == key_id)
                && binding
                    .endpoint_id
                    .is_none_or(|endpoint_id| attempt.endpoint.id == endpoint_id)
        };
        if !self.attempts.iter().any(matches_attempt) {
            return false;
        }
        self.attempts.sort_by_key(|attempt| {
            (
                !matches_attempt(attempt),
                attempt.provider.id != binding.provider_id,
            )
        });
        true
    }
}

pub(crate) fn apply_affinity_to_plan(
    state: &SharedState,
    identity: Option<&AffinityIdentity>,
    existing: Option<AffinityBinding>,
    plan: &mut UpstreamPlan,
) -> Option<AffinityBinding> {
    if !plan.sticky {
        return None;
    }
    let identity = identity?;
    if let Some(binding) = existing {
        if plan.prefer_target(binding)
            || plan
                .transient_spill_provider_ids
                .contains(&binding.provider_id)
        {
            return Some(binding);
        }
        let _ = state
            .affinity
            .clear_if_provider(identity, binding.provider_id);
    }

    let first = plan.attempts.first()?;
    let bound_key_id = provider_binds_key_affinity(&first.provider).then_some(first.key.id);
    let binding = state.affinity.claim_target(
        identity,
        first.provider.id,
        bound_key_id,
        Some(first.endpoint.id),
        util::now_ms(),
    );
    let _ = plan.prefer_target(binding);
    Some(binding)
}

const MAX_PROVIDER_SWITCHES: usize = crate::resilience::MAX_ATTEMPTS - 1;
pub(crate) const MAX_DISTINCT_PROVIDERS: usize = MAX_PROVIDER_SWITCHES + 1;

fn finalize_avoided_schedulable_providers(
    schedulable: &mut Vec<SchedulableProvider>,
    avoided_schedulable: Vec<(SchedulableProvider, RouteCandidateTrace)>,
    diagnostics: &mut RouteDiagnostics,
) {
    if avoided_schedulable.is_empty() {
        return;
    }
    if schedulable.is_empty() {
        // Last-resort guard: never self-sabotage into HTTP 503 when the avoided
        // provider is the sole healthy target capable of serving this model.
        for (provider, trace) in avoided_schedulable {
            diagnostics.candidates.push(trace);
            schedulable.push(provider);
        }
    } else {
        for (provider, _) in avoided_schedulable {
            diagnostics.reject(
                Some(provider.route.provider.id),
                &provider.route.upstream_model,
                "runtime",
                "affinity_provider_avoided",
                "provider is temporarily avoided for this affinity identity",
            );
        }
    }
}

#[derive(Clone, Debug)]
struct ProviderRoute {
    provider: UpstreamProvider,
    upstream_model: String,
    route_priority: i32,
    route_weight: i32,
    protocol: ProtocolPlan,
}

struct SchedulableProvider {
    route: ProviderRoute,
    effective_priority: i32,
    effective_weight: i32,
    keys: Vec<UpstreamKey>,
    endpoints: Vec<crate::types::UpstreamEndpoint>,
    price: Option<PriceVersion>,
}

pub(crate) async fn build_upstream_plan(
    state: &SharedState,
    api_format: ApiFormat,
    requested_model: &str,
    api_key: &ApiKeyAuth,
    affinity: Option<&AffinityIdentity>,
    allow_responses_via_chat: bool,
    operation: ProxyOperation,
) -> Result<UpstreamPlan, RouteResolutionError> {
    let snap = state
        .caches
        .upstream
        .get(&state.db, &state.config.master_key)
        .await
        .map_err(|message| {
            RouteResolutionError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "upstream_snapshot_failed",
                message,
                RouteDiagnostics::default(),
            )
        })?;

    let runtime = state.runtime_settings.snapshot();
    let now_ms = util::now_ms();
    let (routes, mut diagnostics) =
        collect_provider_routes(&snap, api_format, requested_model, allow_responses_via_chat)?;

    let policy = active_route_policy(&snap, requested_model);
    let affinity = if policy.is_none_or(|p| p.sticky) {
        affinity
    } else {
        None
    };
    let mut authorized_routes = Vec::new();
    for route in routes {
        if api_key.allowed_provider_ids.contains(&route.provider.id) {
            authorized_routes.push(route);
        } else {
            diagnostics.reject(
                Some(route.provider.id),
                &route.upstream_model,
                "authorization",
                "provider_denied",
                "API key does not allow this upstream",
            );
        }
    }
    if authorized_routes.is_empty() {
        return Err(RouteResolutionError::new(
            StatusCode::FORBIDDEN,
            "permission_error",
            "model_not_authorized",
            format!(
                "Model \"{requested_model}\" is registered, but this API key is not authorized for any matching provider"
            ),
            diagnostics,
        ));
    }

    let mut enabled_routes = Vec::new();
    for route in authorized_routes {
        if route.provider.enabled {
            enabled_routes.push(route);
        } else {
            diagnostics.reject(
                Some(route.provider.id),
                &route.upstream_model,
                "static_configuration",
                "provider_disabled",
                "provider is disabled",
            );
        }
    }
    if enabled_routes.is_empty() {
        return Err(RouteResolutionError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "upstream_configuration_error",
            "no_enabled_upstream_provider",
            format!("Model \"{requested_model}\" has no enabled upstream provider"),
            diagnostics,
        ));
    }

    let count_tokens = operation == ProxyOperation::CountTokens;
    let retry_at_ms = if count_tokens {
        None
    } else {
        enabled_routes
            .iter()
            .filter_map(|route| {
                crate::routing_availability::provider_retry_at(
                    state,
                    &snap,
                    &route.provider,
                    Some(&route.upstream_model),
                )
            })
            .min()
    };
    let route_sticky = policy.is_none_or(|p| p.sticky);
    let existing_affinity = if route_sticky {
        affinity.and_then(|identity| state.affinity.lookup(identity, now_ms))
    } else {
        None
    };
    let affinity_provider_id = existing_affinity.map(|binding| binding.provider_id);
    let mut schedulable = Vec::new();
    let mut avoided_schedulable: Vec<(SchedulableProvider, RouteCandidateTrace)> = Vec::new();
    let mut transient_spill_provider_ids = HashSet::new();
    let mut key_ready_providers = 0usize;
    let mut static_ready_providers = 0usize;
    let mut quota_blocked_keys: Vec<(i64, i64)> = Vec::new();
    for route in enabled_routes {
        let provider = &route.provider;

        let model_keys = snap
            .keys_by_provider
            .get(&provider.id)
            .map(|items| {
                items
                    .iter()
                    .filter(|key| key_allows_model(&snap, key.id, &route.upstream_model))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if model_keys.is_empty() {
            diagnostics.reject(
                Some(provider.id),
                &route.upstream_model,
                "static_configuration",
                "no_upstream_key_for_model",
                "provider has no upstream key registered for this model",
            );
            continue;
        }
        let enabled_model_keys = model_keys
            .into_iter()
            .filter(|key| key.enabled)
            .collect::<Vec<_>>();
        if enabled_model_keys.is_empty() {
            diagnostics.reject(
                Some(provider.id),
                &route.upstream_model,
                "static_configuration",
                "no_enabled_upstream_key",
                "all upstream keys registered for this model are disabled",
            );
            continue;
        }
        key_ready_providers += 1;

        let mut endpoints = snap
            .endpoints_by_provider
            .get(&provider.id)
            .map(|items| {
                items
                    .iter()
                    .filter(|endpoint| endpoint.enabled)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if endpoints.is_empty() {
            diagnostics.reject(
                Some(provider.id),
                &route.upstream_model,
                "static_configuration",
                "no_enabled_upstream_endpoint",
                "provider has no enabled upstream endpoint",
            );
            continue;
        }
        static_ready_providers += 1;
        if count_tokens {
            endpoints.retain(|endpoint| {
                supports_count_tokens(
                    route.protocol,
                    &endpoint.base_url,
                    &state.config.responses_input_tokens_uris,
                )
            });
            if endpoints.is_empty() {
                continue;
            }
        }

        let affinity_avoided = affinity.is_some_and(|identity| {
            state
                .affinity
                .is_provider_avoided(identity, provider.id, now_ms)
        });
        if !count_tokens
            && let provider_runtime = state.provider_runtime.snapshot(provider, now_ms)
            && !provider_runtime.available
        {
            let (code, message) = if provider_runtime.state == crate::health::CircuitState::Open {
                ("provider_circuit_open", "provider circuit is open")
            } else if provider_runtime.state == crate::health::CircuitState::HalfOpen {
                (
                    "recovery_probe_in_progress",
                    "provider recovery probe is already in progress",
                )
            } else {
                state.metrics.record_provider_capacity_skip();
                transient_spill_provider_ids.insert(provider.id);
                (
                    "provider_capacity_exhausted",
                    "provider concurrency capacity is exhausted",
                )
            };
            diagnostics.reject(
                Some(provider.id),
                &route.upstream_model,
                "runtime",
                code,
                message,
            );
            continue;
        }
        let keys = enabled_model_keys
            .into_iter()
            .filter(|key| {
                if count_tokens {
                    return true;
                }
                let availability = crate::routing_availability::account(
                    state,
                    &snap,
                    provider,
                    key,
                    Some(&route.upstream_model),
                    false,
                );
                if availability.reason == Some("quota_unavailable") {
                    state.metrics.record_quota_cooldown_skip();
                    quota_blocked_keys.push((provider.id, key.id));
                }
                if !availability.available {
                    diagnostics.reject(
                        Some(provider.id),
                        &route.upstream_model,
                        "runtime",
                        availability.reason.unwrap_or("account_unavailable"),
                        "upstream account or its connection path is temporarily unavailable",
                    );
                }
                availability.available
            })
            .collect::<Vec<_>>();
        if keys.is_empty() {
            transient_spill_provider_ids.insert(provider.id);
            continue;
        }
        let ranked_keys = if count_tokens {
            selector::rank_key_refs(&keys)
        } else {
            selector::rank_key_refs_with_health(&keys, &state.upstream_key_health, now_ms)
        };
        let preserve_bound_key = provider_binds_key_affinity(provider)
            && existing_affinity.is_some_and(|binding| {
                binding.provider_id == provider.id
                    && binding
                        .upstream_key_id
                        .is_some_and(|key_id| ranked_keys.iter().any(|key| key.id == key_id))
            });
        let ranked_keys = order_keys_for_provider(
            state,
            &snap,
            provider.id,
            &provider.key_selection_strategy,
            &ranked_keys,
            preserve_bound_key,
        );
        if ranked_keys.is_empty() {
            transient_spill_provider_ids.insert(provider.id);
            diagnostics.reject(
                Some(provider.id),
                &route.upstream_model,
                "runtime",
                "no_healthy_upstream_key",
                "all model-capable upstream keys are unhealthy or circuit-open",
            );
            continue;
        }

        let mut ranked_endpoints = if count_tokens {
            endpoints.sort_by_key(|endpoint| (endpoint.priority, endpoint.id));
            endpoints
        } else {
            selector::rank_endpoint_refs_with_health(
                &endpoints,
                &state.endpoint_health,
                runtime.endpoint_selector_strategy,
                now_ms,
            )
        };
        if !provider.endpoint_failover {
            ranked_endpoints.truncate(1);
        }
        if ranked_endpoints.is_empty() {
            diagnostics.reject(
                Some(provider.id),
                &route.upstream_model,
                "runtime",
                "no_healthy_upstream_endpoint",
                "all enabled upstream endpoints are unhealthy or circuit-open",
            );
            continue;
        }

        let effective_priority = route.route_priority;
        let effective_weight = route.route_weight;
        let price =
            snap.find_price_for_request(provider.id, requested_model, &route.upstream_model);
        let candidate_trace = RouteCandidateTrace {
            provider_id: provider.id,
            upstream_model: route.upstream_model.clone(),
            priority: effective_priority,
            weight: effective_weight,
            attempt_budget: provider.max_attempts,
            upstream_api_format: api_format_name(route.protocol.upstream_api_format),
            conversion_mode: route.protocol.conversion_name(),
        };
        let candidate_provider = SchedulableProvider {
            route,
            effective_priority,
            effective_weight,
            keys: ranked_keys,
            endpoints: ranked_endpoints.into_iter().cloned().collect(),
            price,
        };
        if affinity_avoided {
            avoided_schedulable.push((candidate_provider, candidate_trace));
        } else {
            diagnostics.candidates.push(candidate_trace);
            schedulable.push(candidate_provider);
        }
    }

    finalize_avoided_schedulable_providers(&mut schedulable, avoided_schedulable, &mut diagnostics);

    let use_local_count = count_tokens && static_ready_providers > 0 && schedulable.is_empty();
    if schedulable.is_empty() && !use_local_count {
        if key_ready_providers == 0 {
            return Err(RouteResolutionError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "upstream_configuration_error",
                "no_upstream_key_for_model",
                format!(
                    "Model \"{requested_model}\" has no enabled upstream key registered for this model"
                ),
                diagnostics,
            ));
        }
        if static_ready_providers == 0 {
            return Err(RouteResolutionError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "upstream_configuration_error",
                "no_enabled_upstream_endpoint",
                format!("Model \"{requested_model}\" has no enabled upstream endpoint"),
                diagnostics,
            ));
        }
        if !quota_blocked_keys.is_empty() {
            log::warn!(
                "model {requested_model} is blocked by exhausted upstream quota on {} account(s); retry_at_ms={retry_at_ms:?}",
                quota_blocked_keys.len()
            );
        }
        let mut error = RouteResolutionError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "upstream_unavailable",
            "all_upstreams_temporarily_unavailable",
            format!(
                "All upstream targets for model \"{requested_model}\" are temporarily unavailable"
            ),
            diagnostics,
        );
        error.retry_at_ms = retry_at_ms;
        return Err(error);
    }

    let route_rotation = policy
        .filter(|p| p.mode == "round_robin")
        .map(|p| (state.key_rotation.as_ref(), p.model_name.as_str()));
    let mut attempts = build_scheduled_attempts_with_rotation(
        schedulable,
        affinity_provider_id,
        operation,
        route_rotation,
    );
    let model_fallback = policy.is_some_and(|p| p.model_fallback);
    if !model_fallback && let Some(first) = attempts.first() {
        let primary_model = first.upstream_model.clone();
        attempts.retain(|a| a.upstream_model == primary_model);
    }
    if policy.is_some_and(|p| !p.failover)
        && let Some(first) = attempts.first()
    {
        let id = first.provider.id;
        attempts.retain(|a| a.provider.id == id);
    }

    if attempts.is_empty() && !use_local_count {
        let mut error = RouteResolutionError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "upstream_unavailable",
            "all_upstreams_temporarily_unavailable",
            format!(
                "All upstream targets for model \"{requested_model}\" are temporarily unavailable"
            ),
            diagnostics,
        );
        error.retry_at_ms = retry_at_ms;
        return Err(error);
    }

    Ok(UpstreamPlan {
        route_policy: policy.and_then(|p| serde_json::to_value(p).ok()),
        sticky: policy.is_none_or(|p| p.sticky),
        model_fallback,
        runtime,
        attempts,
        transient_spill_provider_ids,
        diagnostics,
    })
}

#[cfg(test)]
fn build_scheduled_attempts(
    schedulable: Vec<SchedulableProvider>,
    affinity_provider_id: Option<i64>,
    operation: ProxyOperation,
) -> Vec<ResolvedUpstream> {
    build_scheduled_attempts_with_rotation(schedulable, affinity_provider_id, operation, None)
}

fn build_scheduled_attempts_with_rotation(
    schedulable: Vec<SchedulableProvider>,
    affinity_provider_id: Option<i64>,
    operation: ProxyOperation,
    route_rotation: Option<(&crate::key_rotation::KeyRotationBook, &str)>,
) -> Vec<ResolvedUpstream> {
    let mut attempts = Vec::new();
    let mut ordered = order_schedulable_providers_with_rotation(
        schedulable,
        affinity_provider_id,
        route_rotation,
    );
    if operation == ProxyOperation::CountTokens {
        ordered.sort_by_key(|provider| provider.route.protocol.is_messages_conversion());
    }
    let (max_providers, max_endpoints) = if operation == ProxyOperation::CountTokens {
        (usize::MAX, usize::MAX)
    } else {
        (MAX_DISTINCT_PROVIDERS, crate::resilience::MAX_ATTEMPTS)
    };
    for scheduled in ordered.into_iter().take(max_providers) {
        // Keep sibling candidates even when an earlier pair is skipped after cooling.
        // Actual sends enforce the configured provider limit and the shared request limit.
        for endpoint in scheduled.endpoints.iter().take(max_endpoints) {
            for key in scheduled.keys.iter().take(crate::resilience::MAX_ATTEMPTS) {
                attempts.push(ResolvedUpstream {
                    upstream_model: scheduled.route.upstream_model.clone(),
                    provider: scheduled.route.provider.clone(),
                    endpoint: endpoint.clone(),
                    key: key.clone(),
                    price: scheduled.price.clone(),
                    protocol: scheduled.route.protocol,
                });
            }
        }
    }
    attempts
}

fn active_route_policy<'a>(
    snap: &'a UpstreamSnapshot,
    requested_model: &str,
) -> Option<&'a crate::db::upstream_config::RoutePolicy> {
    if requested_model != "*"
        && let Some(policy) = crate::db::upstream_config::resolve_matching_policy(
            &snap.route_policies,
            requested_model,
        )
        && policy.enabled
    {
        return Some(policy);
    }
    snap.route_policies.get("*")
}

fn collect_provider_routes(
    snap: &UpstreamSnapshot,
    api_format: ApiFormat,
    requested_model: &str,
    allow_responses_via_chat: bool,
) -> Result<(Vec<ProviderRoute>, RouteDiagnostics), RouteResolutionError> {
    let mut diagnostics = RouteDiagnostics::default();
    if !snap.is_model_globally_enabled(requested_model) {
        diagnostics.reject(
            None,
            requested_model,
            "model_policy",
            "model_disabled",
            "model is disabled by the gateway policy",
        );
        return Err(RouteResolutionError::new(
            StatusCode::FORBIDDEN,
            "permission_error",
            "model_disabled",
            format!("Model \"{requested_model}\" is disabled"),
            diagnostics,
        ));
    }

    let mut routes = Vec::new();
    let mut inventory_candidates = 0usize;
    let mut route_candidates = 0usize;

    if requested_model != "*"
        && let Some(policy) = crate::db::upstream_config::resolve_matching_policy(
            &snap.route_policies,
            requested_model,
        )
    {
        if !policy.enabled {
            if policy.has_model_mapping() || policy.targets.is_empty() {
                diagnostics.reject(
                    None,
                    requested_model,
                    "model_policy",
                    "model_disabled",
                    "model rule is disabled",
                );
                return Err(RouteResolutionError::new(
                    StatusCode::FORBIDDEN,
                    "permission_error",
                    "model_disabled",
                    format!("Model \"{requested_model}\" is disabled"),
                    diagnostics,
                ));
            }
        } else {
            if policy.targets.is_empty() {
                return Err(RouteResolutionError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "upstream_configuration_error",
                    "model_route_unavailable",
                    "model route has no eligible targets",
                    diagnostics,
                ));
            }
            let weighted = policy.mode == "weighted";
            let round_robin = policy.mode == "round_robin";
            let required_primary_model = (policy.mode == "ordered" && !policy.model_fallback)
                .then(|| policy.primary_upstream_model(requested_model))
                .flatten();
            let mut seen = HashSet::new();
            for target in &policy.targets {
                let upstream_model = target.effective_upstream_model(requested_model);
                if !target.enabled {
                    diagnostics.reject(
                        Some(target.provider_id),
                        upstream_model,
                        "model_inventory",
                        "alias_target_disabled",
                        "model route target is disabled",
                    );
                    continue;
                }
                if let Some(primary) = required_primary_model
                    && upstream_model != primary
                {
                    diagnostics.reject(
                        Some(target.provider_id),
                        upstream_model,
                        "model_route",
                        "model_fallback_disabled",
                        "cross-model automatic fallback is disabled on this route",
                    );
                    continue;
                }
                let Some(provider) = snap
                    .providers
                    .iter()
                    .find(|provider| provider.id == target.provider_id)
                else {
                    diagnostics.reject(
                        Some(target.provider_id),
                        upstream_model,
                        "model_inventory",
                        "provider_not_found",
                        "model route target references a missing provider",
                    );
                    continue;
                };
                if let Some((code, message)) =
                    provider_model_rejection(snap, provider.id, upstream_model)
                {
                    diagnostics.reject(
                        Some(provider.id),
                        upstream_model,
                        "model_inventory",
                        code,
                        message,
                    );
                    continue;
                }
                inventory_candidates += 1;
                if !snap.is_model_globally_enabled(upstream_model) {
                    diagnostics.reject(
                        Some(provider.id),
                        upstream_model,
                        "model_policy",
                        "model_disabled",
                        "upstream model is disabled by the gateway policy",
                    );
                    continue;
                }
                route_candidates += 1;
                let Some(protocol) = provider_protocol_plan(
                    snap,
                    provider,
                    api_format,
                    upstream_model,
                    allow_responses_via_chat,
                ) else {
                    let (code, message) = protocol_rejection(
                        snap,
                        provider,
                        api_format,
                        upstream_model,
                        allow_responses_via_chat,
                    );
                    diagnostics.reject(
                        Some(provider.id),
                        upstream_model,
                        "protocol",
                        code,
                        message,
                    );
                    continue;
                };
                if seen.insert((target.provider_id, upstream_model.to_string())) {
                    routes.push(ProviderRoute {
                        provider: provider.clone(),
                        upstream_model: upstream_model.to_string(),
                        route_priority: if round_robin { 100 } else { target.priority },
                        route_weight: if weighted { target.weight.max(1) } else { 0 },
                        protocol,
                    });
                }
            }
            return finish_route_collection(
                requested_model,
                routes,
                diagnostics,
                inventory_candidates,
                route_candidates,
            );
        }
    }

    let (upstream_model, forced_provider_id) =
        if let Some(target) = snap.alias_to_provider_model.get(requested_model) {
            if !target.enabled {
                diagnostics.reject(
                    Some(target.provider_id),
                    &target.upstream_model,
                    "model_policy",
                    "model_disabled",
                    "legacy model alias is disabled",
                );
                return Err(RouteResolutionError::new(
                    StatusCode::FORBIDDEN,
                    "permission_error",
                    "model_disabled",
                    format!("Model \"{requested_model}\" is disabled"),
                    diagnostics,
                ));
            }
            (target.upstream_model.clone(), Some(target.provider_id))
        } else {
            (requested_model.to_string(), None)
        };
    if !snap.is_model_globally_enabled(&upstream_model) {
        diagnostics.reject(
            forced_provider_id,
            &upstream_model,
            "model_policy",
            "model_disabled",
            "upstream model is disabled by the gateway policy",
        );
        return Err(RouteResolutionError::new(
            StatusCode::FORBIDDEN,
            "permission_error",
            "model_disabled",
            format!("Model \"{requested_model}\" is disabled"),
            diagnostics,
        ));
    }
    let default_policy = snap.route_policies.get("*");
    let default_weighted = default_policy.is_some_and(|p| p.mode == "weighted");
    let default_round_robin = default_policy.is_some_and(|p| p.mode == "round_robin");
    for provider in &snap.providers {
        if forced_provider_id.is_some_and(|id| id != provider.id) {
            continue;
        }
        if let Some((code, message)) = provider_model_rejection(snap, provider.id, &upstream_model)
        {
            diagnostics.reject(
                Some(provider.id),
                &upstream_model,
                "model_inventory",
                code,
                message,
            );
            continue;
        }
        inventory_candidates += 1;
        let default_target = default_policy.and_then(|policy| {
            policy
                .targets
                .iter()
                .find(|target| target.provider_id == provider.id && target.enabled)
        });
        if default_policy.is_some() && default_target.is_none() {
            diagnostics.reject(
                Some(provider.id),
                &upstream_model,
                "model_route",
                "model_route_excluded",
                "default route excludes this upstream",
            );
            continue;
        }
        route_candidates += 1;
        let Some(protocol) = provider_protocol_plan(
            snap,
            provider,
            api_format,
            &upstream_model,
            allow_responses_via_chat,
        ) else {
            let (code, message) = protocol_rejection(
                snap,
                provider,
                api_format,
                &upstream_model,
                allow_responses_via_chat,
            );
            diagnostics.reject(
                Some(provider.id),
                &upstream_model,
                "protocol",
                code,
                message,
            );
            continue;
        };
        let route_priority = if default_round_robin {
            100
        } else {
            default_target.map_or(100, |t| t.priority)
        };
        let route_weight = if default_weighted {
            default_target.map_or(1, |t| t.weight).max(1)
        } else {
            0
        };
        routes.push(ProviderRoute {
            provider: provider.clone(),
            upstream_model: upstream_model.clone(),
            route_priority,
            route_weight,
            protocol,
        });
    }
    finish_route_collection(
        requested_model,
        routes,
        diagnostics,
        inventory_candidates,
        route_candidates,
    )
}

fn provider_model_rejection(
    snap: &UpstreamSnapshot,
    provider_id: i64,
    upstream_model: &str,
) -> Option<(&'static str, &'static str)> {
    let models = snap.provider_models_by_provider.get(&provider_id)?;
    let Some(state) = models.get(upstream_model) else {
        return Some((
            "provider_model_not_registered",
            "provider model inventory does not contain this model",
        ));
    };
    if !state.enabled {
        return Some(("provider_model_disabled", "provider model is disabled"));
    }
    if !state.available {
        return Some((
            "provider_model_unavailable",
            "provider model is not present in the latest synchronized inventory",
        ));
    }
    None
}

fn protocol_rejection(
    snap: &UpstreamSnapshot,
    provider: &UpstreamProvider,
    api_format: ApiFormat,
    upstream_model: &str,
    allow_responses_via_chat: bool,
) -> (&'static str, &'static str) {
    if api_format == ApiFormat::AnthropicMessages {
        if provider.provider_type == "openai_compatible" {
            if snap
                .provider_model_state(provider.id, upstream_model)
                .is_some_and(|state| !state.messages_via_chat_enabled)
            {
                return (
                    "messages_via_chat_disabled",
                    "Chat-to-Messages conversion is disabled for this provider model",
                );
            }
        } else if matches!(
            provider.provider_type.as_str(),
            "openai" | "openai_compatible_responses"
        ) {
            return (
                "messages_via_responses_disabled",
                "Responses-to-Messages conversion is disabled for this provider model",
            );
        } else if provider.provider_type != "anthropic" {
            return (
                "messages_provider_protocol_unsupported",
                "the Messages API requires a native Messages upstream or an enabled Messages conversion",
            );
        }
    }
    if api_format == ApiFormat::Gemini && provider.provider_type != crate::gemini::PROVIDER_TYPE {
        return (
            "gemini_provider_protocol_unsupported",
            "the Gemini API requires a native Gemini upstream",
        );
    }
    if provider.provider_type == "openai_compatible" && api_format == ApiFormat::Responses {
        if !allow_responses_via_chat {
            return (
                "provider_protocol_unsupported",
                "this transport requires a native Responses upstream",
            );
        }
        if snap
            .provider_model_state(provider.id, upstream_model)
            .is_some_and(|state| !state.responses_via_chat_enabled)
        {
            return (
                "responses_via_chat_disabled",
                "Responses-to-Chat conversion is disabled for this provider model",
            );
        }
    }
    (
        "provider_protocol_unsupported",
        "provider does not support the requested client API format",
    )
}

fn finish_route_collection(
    requested_model: &str,
    routes: Vec<ProviderRoute>,
    diagnostics: RouteDiagnostics,
    inventory_candidates: usize,
    route_candidates: usize,
) -> Result<(Vec<ProviderRoute>, RouteDiagnostics), RouteResolutionError> {
    if !routes.is_empty() {
        return Ok((routes, diagnostics));
    }
    if route_candidates > 0 {
        return Err(RouteResolutionError::new(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "model_protocol_unsupported",
            format!(
                "Model \"{requested_model}\" is registered, but no matching provider supports the requested API format or conversion"
            ),
            diagnostics,
        ));
    }
    if inventory_candidates > 0 {
        let all_policy_disabled = diagnostics
            .rejections
            .iter()
            .any(|rejection| rejection.code == "model_disabled")
            && diagnostics
                .rejections
                .iter()
                .all(|rejection| rejection.code != "model_route_excluded");
        if all_policy_disabled {
            return Err(RouteResolutionError::new(
                StatusCode::FORBIDDEN,
                "permission_error",
                "model_disabled",
                format!("Model \"{requested_model}\" is disabled"),
                diagnostics,
            ));
        }
        return Err(RouteResolutionError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "upstream_configuration_error",
            "model_route_unavailable",
            format!(
                "Model \"{requested_model}\" is registered, but its gateway route excludes all matching providers"
            ),
            diagnostics,
        ));
    }
    let model_known_but_inactive = diagnostics.rejections.iter().any(|rejection| {
        matches!(
            rejection.code,
            "provider_model_disabled" | "provider_model_unavailable" | "alias_target_disabled"
        )
    });
    if model_known_but_inactive {
        return Err(RouteResolutionError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "upstream_configuration_error",
            "model_not_available",
            format!(
                "Model \"{requested_model}\" exists in synchronized inventory but is disabled or unavailable"
            ),
            diagnostics,
        ));
    }
    Err(RouteResolutionError::new(
        StatusCode::NOT_FOUND,
        "invalid_request_error",
        "model_not_found",
        format!("Model \"{requested_model}\" is not registered by any provider"),
        diagnostics,
    ))
}

#[cfg(test)]
fn order_schedulable_providers(
    providers: Vec<SchedulableProvider>,
    affinity_provider_id: Option<i64>,
) -> Vec<SchedulableProvider> {
    order_schedulable_providers_with_rotation(providers, affinity_provider_id, None)
}

fn order_schedulable_providers_with_rotation(
    mut providers: Vec<SchedulableProvider>,
    affinity_provider_id: Option<i64>,
    route_rotation: Option<(&crate::key_rotation::KeyRotationBook, &str)>,
) -> Vec<SchedulableProvider> {
    let mut ordered = Vec::with_capacity(providers.len());
    let mut pinned_affinity = false;
    if let Some(provider_id) = affinity_provider_id
        && let Some((index, _)) = providers
            .iter()
            .enumerate()
            .filter(|(_, provider)| provider.route.provider.id == provider_id)
            .min_by_key(|(idx, provider)| (provider.effective_priority, *idx))
    {
        ordered.push(providers.swap_remove(index));
        pinned_affinity = true;
    }

    while !providers.is_empty() {
        let best_priority = providers
            .iter()
            .map(|provider| provider.effective_priority)
            .min()
            .unwrap_or(i32::MAX);
        let mut priority_group = Vec::new();
        let mut remaining = Vec::new();
        for provider in providers {
            if provider.effective_priority == best_priority {
                priority_group.push(provider);
            } else {
                remaining.push(provider);
            }
        }
        if let Some((rotation, route_key)) = route_rotation
            && !pinned_affinity
        {
            priority_group.sort_by_key(|p| p.route.provider.id);
            rotation.rotate_route_in_place(route_key, &mut priority_group);
            ordered.append(&mut priority_group);
            providers = remaining;
            continue;
        }
        while !priority_group.is_empty() {
            if priority_group.iter().all(|p| p.effective_weight == 0) {
                priority_group.sort_by_key(|p| p.route.provider.id);
                ordered.append(&mut priority_group);
                break;
            }
            let selected = weighted_sample_provider(&priority_group);
            ordered.push(priority_group.swap_remove(selected));
        }
        providers = remaining;
    }
    ordered
}

fn weighted_sample_provider(providers: &[SchedulableProvider]) -> usize {
    let total_weight = providers
        .iter()
        .map(|provider| provider.effective_weight.max(0) as i64)
        .sum::<i64>();
    if total_weight <= 0 {
        return fastrand::usize(..providers.len());
    }
    let mut offset = fastrand::i64(0..total_weight);
    for (index, provider) in providers.iter().enumerate() {
        let weight = provider.effective_weight.max(0) as i64;
        if offset < weight {
            return index;
        }
        offset -= weight;
    }
    providers.len() - 1
}

fn key_allows_model(snap: &UpstreamSnapshot, key_id: i64, upstream_model: &str) -> bool {
    snap.key_allows_model(key_id, upstream_model)
}

fn order_keys_for_provider(
    state: &SharedState,
    snap: &UpstreamSnapshot,
    provider_id: i64,
    strategy: &str,
    ranked_keys: &[&UpstreamKey],
    preserve_bound_key: bool,
) -> Vec<UpstreamKey> {
    let mut keys = ranked_keys
        .iter()
        .map(|key| (*key).clone())
        .collect::<Vec<_>>();
    if strategy == "quota_priority" {
        keys.sort_by_key(|key| key.id);
        let rotated = if preserve_bound_key {
            keys
        } else {
            state.key_rotation.rotate_provider(provider_id, &keys)
        };
        let mut indexed = rotated.into_iter().enumerate().collect::<Vec<_>>();
        indexed.sort_by_key(|(tie_idx, key)| {
            let score = snap
                .codex_oauth_by_key
                .get(&key.id)
                .map(crate::codex_oauth::CodexOAuthRoutingAccount::remaining_quota_score)
                .unwrap_or(5_000);
            (std::cmp::Reverse(score), *tie_idx)
        });
        indexed.into_iter().map(|(_, key)| key).collect()
    } else if matches!(strategy, "round_robin" | "sticky_round_robin") {
        keys.sort_by_key(|key| key.id);
        if preserve_bound_key {
            keys
        } else {
            state.key_rotation.rotate_provider(provider_id, &keys)
        }
    } else if strategy == "ordered" {
        keys.sort_by_key(|key| (key.priority, key.id));
        keys
    } else {
        keys
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FailureScope {
    Success,
    Key,
    Quota,
    Model,
    Provider,
    Client,
}

impl FailureScope {
    pub(crate) fn is_retryable(self) -> bool {
        matches!(self, Self::Key | Self::Quota | Self::Model | Self::Provider)
    }

    pub(crate) fn should_migrate_affinity(self) -> bool {
        matches!(self, Self::Key | Self::Model | Self::Provider)
    }

    pub(crate) fn should_avoid_affinity_immediately(self) -> bool {
        matches!(self, Self::Model | Self::Provider)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutcomeOrigin {
    UpstreamResponse,
    UpstreamEvent,
    LocalTransport,
    Gateway,
}

pub(crate) fn classify_failure_scope(status: Option<i32>, origin: OutcomeOrigin) -> FailureScope {
    if origin == OutcomeOrigin::LocalTransport {
        return FailureScope::Provider;
    }
    match status {
        Some(200..=399) => FailureScope::Success,
        Some(401 | 403) => FailureScope::Key,
        Some(402 | 429) => FailureScope::Quota,
        Some(404) => FailureScope::Model,
        Some(408 | 409 | 425) => FailureScope::Provider,
        Some(code) if code >= 500 => FailureScope::Provider,
        Some(400..=499) => FailureScope::Client,
        _ => FailureScope::Provider,
    }
}

pub(crate) struct AttemptOutcome<'a> {
    pub(crate) status: Option<i32>,
    pub(crate) origin: OutcomeOrigin,
    pub(crate) error_type: Option<&'a str>,
    pub(crate) error_message: Option<&'a str>,
    pub(crate) observed_latency_ms: Option<i64>,
}

impl<'a> AttemptOutcome<'a> {
    pub(crate) fn upstream_response(
        status: i32,
        error_type: Option<&'a str>,
        error_message: Option<&'a str>,
        observed_latency_ms: Option<i64>,
    ) -> Self {
        Self {
            status: Some(status),
            origin: OutcomeOrigin::UpstreamResponse,
            error_type,
            error_message,
            observed_latency_ms,
        }
    }

    pub(crate) fn local_provider(
        status: Option<i32>,
        error_type: &'a str,
        error_message: &'a str,
        observed_latency_ms: Option<i64>,
    ) -> Self {
        Self {
            status,
            origin: OutcomeOrigin::LocalTransport,
            error_type: Some(error_type),
            error_message: Some(error_message),
            observed_latency_ms,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttemptReservationError {
    Provider,
    Key,
    Endpoint,
    Quota,
}

pub(crate) struct UpstreamAttemptReservation {
    error_book: Option<(
        std::sync::Arc<crate::provider_runtime::ProviderRuntimeBook>,
        i64,
        i64,
        i64,
    )>,
    capacity: Option<ProviderCapacityPermit>,
    provider: Option<ProviderAttemptGuard>,
    endpoint: Option<RuntimeHealthAttemptGuard>,
    key: Option<RuntimeHealthAttemptGuard>,
}

impl UpstreamAttemptReservation {
    /// Recheck after auth refresh or backoff: another request may have opened a breaker.
    pub(crate) fn is_current(&self) -> bool {
        self.provider
            .as_ref()
            .is_none_or(ProviderAttemptGuard::is_current)
            && self
                .endpoint
                .as_ref()
                .is_none_or(RuntimeHealthAttemptGuard::is_current)
            && self
                .key
                .as_ref()
                .is_none_or(RuntimeHealthAttemptGuard::is_current)
    }

    pub(crate) fn finish(mut self, outcome: AttemptOutcome<'_>, metrics: &crate::metrics::Metrics) {
        let scope = classify_failure_scope(outcome.status, outcome.origin);
        self.finish_with_scope(outcome, scope, metrics);
    }

    pub(crate) fn finish_with_scope(
        &mut self,
        outcome: AttemptOutcome<'_>,
        scope: FailureScope,
        metrics: &crate::metrics::Metrics,
    ) {
        if scope != FailureScope::Success
            && let Some((book, provider, endpoint, key)) = &self.error_book
        {
            book.record_error(
                *provider,
                *endpoint,
                *key,
                format!("{scope:?}"),
                outcome.status,
            );
        }
        let now_ms = util::now_ms();
        let error_type = outcome.error_type.unwrap_or("upstream_error");
        let error_message = outcome.error_message.unwrap_or("upstream attempt failed");

        match scope {
            FailureScope::Success => {
                if let Some(endpoint) = self.endpoint.take() {
                    endpoint.success(outcome.status, outcome.observed_latency_ms, now_ms);
                }
                if let Some(key) = self.key.take() {
                    key.success(outcome.status, outcome.observed_latency_ms, now_ms);
                }
                if let Some(provider) = self.provider.take() {
                    provider.success(outcome.status, outcome.observed_latency_ms, now_ms);
                }
            }
            FailureScope::Key => {
                if let Some(endpoint) = self.endpoint.take() {
                    endpoint.success(outcome.status, outcome.observed_latency_ms, now_ms);
                }
                if let Some(key) = self.key.take() {
                    key.failure(
                        outcome.status,
                        outcome.error_type,
                        outcome.error_message,
                        now_ms,
                    );
                }
                neutral_provider(self.provider.take());
            }
            FailureScope::Model | FailureScope::Client => {
                if let Some(endpoint) = self.endpoint.take() {
                    endpoint.success(outcome.status, outcome.observed_latency_ms, now_ms);
                }
                if let Some(key) = self.key.take() {
                    key.success(outcome.status, outcome.observed_latency_ms, now_ms);
                }
                neutral_provider(self.provider.take());
            }
            FailureScope::Quota => {
                neutral_health(self.endpoint.take(), now_ms);
                neutral_health(self.key.take(), now_ms);
                neutral_provider(self.provider.take());
            }
            FailureScope::Provider => {
                if let Some(endpoint) = self.endpoint.take() {
                    endpoint.failure(
                        outcome.status,
                        outcome.error_type,
                        outcome.error_message,
                        now_ms,
                    );
                }
                neutral_health(self.key.take(), now_ms);
                if let Some(provider) = self.provider.take()
                    && provider.failure(outcome.status, error_type, error_message, now_ms)
                        == BreakerTransition::Opened
                {
                    metrics.record_provider_breaker_open();
                }
            }
        }
    }

    pub(crate) fn neutral(mut self) {
        let now_ms = util::now_ms();
        neutral_health(self.endpoint.take(), now_ms);
        neutral_health(self.key.take(), now_ms);
        neutral_provider(self.provider.take());
    }

    pub(crate) fn into_capacity(mut self) -> Option<ProviderCapacityPermit> {
        let now_ms = util::now_ms();
        neutral_health(self.endpoint.take(), now_ms);
        neutral_health(self.key.take(), now_ms);
        neutral_provider(self.provider.take());
        self.capacity.take()
    }
}

fn neutral_health(guard: Option<RuntimeHealthAttemptGuard>, now_ms: i64) {
    if let Some(guard) = guard {
        guard.neutral(now_ms);
    }
}

fn neutral_provider(guard: Option<ProviderAttemptGuard>) {
    if let Some(guard) = guard {
        guard.neutral();
    }
}

pub(crate) fn reserve_attempt(
    state: &SharedState,
    resolved: &ResolvedUpstream,
    now_ms: i64,
) -> Result<UpstreamAttemptReservation, AttemptReservationError> {
    reserve_attempt_inner(state, resolved, now_ms, true, true)
}

pub(crate) fn reserve_ws_connection(
    state: &SharedState,
    resolved: &ResolvedUpstream,
    now_ms: i64,
) -> Result<UpstreamAttemptReservation, AttemptReservationError> {
    reserve_attempt_inner(state, resolved, now_ms, true, false)
}

pub(crate) fn reserve_ws_turn(
    state: &SharedState,
    resolved: &ResolvedUpstream,
    now_ms: i64,
) -> Result<UpstreamAttemptReservation, AttemptReservationError> {
    reserve_attempt_inner(state, resolved, now_ms, false, true)
}

fn reserve_attempt_inner(
    state: &SharedState,
    resolved: &ResolvedUpstream,
    now_ms: i64,
    acquire_capacity: bool,
    reserve_quota: bool,
) -> Result<UpstreamAttemptReservation, AttemptReservationError> {
    let capacity = if acquire_capacity {
        Some(
            state
                .provider_runtime
                .try_acquire_capacity(&resolved.provider)
                .ok_or(AttemptReservationError::Provider)?,
        )
    } else {
        None
    };
    let provider = state
        .provider_runtime
        .try_begin_attempt(&resolved.provider, now_ms)
        .ok_or(AttemptReservationError::Provider)?;
    if provider.is_half_open_probe() {
        state.metrics.record_provider_breaker_probe();
    }
    let key = state
        .upstream_key_health
        .try_begin_attempt_with_policy(
            resolved.key.id,
            now_ms,
            resolved.provider.circuit_breaker_enabled,
            resolved.provider.circuit_breaker_failure_threshold.max(1) as u32,
            resolved.provider.circuit_breaker_open_ms,
        )
        .ok_or(AttemptReservationError::Key)?;
    let endpoint = state
        .endpoint_health
        .try_begin_attempt_with_policy(
            resolved.endpoint.id,
            now_ms,
            resolved.provider.circuit_breaker_enabled,
            resolved.provider.circuit_breaker_failure_threshold.max(1) as u32,
            resolved.provider.circuit_breaker_open_ms,
        )
        .ok_or(AttemptReservationError::Endpoint)?;
    if reserve_quota && !state.quota.reserve_request(resolved.key.id, now_ms) {
        return Err(AttemptReservationError::Quota);
    }
    Ok(UpstreamAttemptReservation {
        error_book: Some((
            state.provider_runtime.clone(),
            resolved.provider.id,
            resolved.endpoint.id,
            resolved.key.id,
        )),
        capacity,
        provider: Some(provider),
        endpoint: Some(endpoint),
        key: Some(key),
    })
}

fn has_remaining_candidate(
    attempts: &[ResolvedUpstream],
    start_index: usize,
    exclusions: &AttemptExclusions,
) -> bool {
    attempts[start_index..]
        .iter()
        .any(|resolved| !exclusions.should_skip(resolved))
}

fn has_remaining_provider_candidate(
    attempts: &[ResolvedUpstream],
    start_index: usize,
    exclusions: &AttemptExclusions,
    provider_id: i64,
) -> bool {
    attempts[start_index..]
        .iter()
        .any(|resolved| resolved.provider.id == provider_id && !exclusions.should_skip(resolved))
}

pub(crate) fn should_retry_response_status(status: i32) -> bool {
    matches!(status, 401 | 402 | 403 | 404 | 408 | 409 | 425 | 429) || status >= 500
}

fn note_affinity_failure(
    state: &SharedState,
    resolved: &ResolvedUpstream,
    scope: FailureScope,
    affinity_identity: Option<&AffinityIdentity>,
    faulted_providers: &mut HashSet<i64>,
) {
    if !scope.should_migrate_affinity() {
        return;
    }
    faulted_providers.insert(resolved.provider.id);
    if scope.should_avoid_affinity_immediately()
        && let Some(identity) = affinity_identity
    {
        let now_ms = util::now_ms();
        state.affinity.mark_provider_failed(
            identity,
            resolved.provider.id,
            now_ms,
            std::time::Duration::from_millis(
                resolved.provider.circuit_breaker_open_ms.max(1) as u64
            ),
        );
    }
}

pub(crate) fn build_upstream_uri(
    base_url: &str,
    path_and_query: Option<&hyper::http::uri::PathAndQuery>,
) -> Result<Uri, String> {
    build_upstream_uri_for(ApiFormat::ChatCompletions, base_url, path_and_query)
}

fn build_upstream_uri_for(
    api_format: ApiFormat,
    base_url: &str,
    path_and_query: Option<&hyper::http::uri::PathAndQuery>,
) -> Result<Uri, String> {
    let Some(pq) = path_and_query else {
        return Err("missing path".to_string());
    };
    if api_format == ApiFormat::Gemini {
        upstream_url::build_upstream_uri_with_default_base(
            base_url,
            pq.as_str(),
            crate::gemini::DEFAULT_BASE_PATH,
        )
    } else {
        upstream_url::build_upstream_uri(base_url, pq.as_str())
    }
}

fn upstream_path_and_query_for_model(
    original: Option<&hyper::http::uri::PathAndQuery>,
    protocol: ProtocolPlan,
    operation: ProxyOperation,
    upstream_model: &str,
    gemini_stream: bool,
) -> Option<hyper::http::uri::PathAndQuery> {
    if protocol.upstream_api_format == ApiFormat::Gemini {
        let action = match operation {
            ProxyOperation::CountTokens => crate::gemini::GeminiAction::CountTokens,
            ProxyOperation::Generate if gemini_stream => {
                crate::gemini::GeminiAction::StreamGenerateContent
            }
            ProxyOperation::Generate => crate::gemini::GeminiAction::GenerateContent,
        };
        return crate::gemini::upstream_model_path(
            upstream_model,
            action,
            original.and_then(|pq| pq.query()),
        )
        .parse()
        .ok();
    }
    upstream_path_and_query(original, protocol, operation)
}

fn upstream_path_and_query(
    original: Option<&hyper::http::uri::PathAndQuery>,
    protocol: ProtocolPlan,
    operation: ProxyOperation,
) -> Option<hyper::http::uri::PathAndQuery> {
    let original = original?;
    let endpoint_path = match protocol.upstream_api_format {
        ApiFormat::ChatCompletions => "/chat/completions",
        ApiFormat::Responses if operation == ProxyOperation::CountTokens => {
            "/responses/input_tokens"
        }
        ApiFormat::Responses => "/responses",
        ApiFormat::AnthropicMessages if operation == ProxyOperation::CountTokens => {
            "/messages/count_tokens"
        }
        ApiFormat::AnthropicMessages => "/messages",
        ApiFormat::Gemini => return None,
    };
    if protocol.conversion == Some(ConversionMode::MessagesViaResponses) {
        return endpoint_path.parse().ok();
    }
    let query = original
        .query()
        .map(|query| format!("?{query}"))
        .unwrap_or_default();
    format!("{endpoint_path}{query}").parse().ok()
}

fn api_format_name(api_format: ApiFormat) -> &'static str {
    match api_format {
        ApiFormat::ChatCompletions => "chat_completions",
        ApiFormat::Responses => "responses",
        ApiFormat::AnthropicMessages => "messages",
        ApiFormat::Gemini => "gemini",
    }
}

pub(crate) fn sanitize_hop_headers(headers: &mut hyper::HeaderMap) {
    let connection_headers = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .collect::<Vec<_>>();
    for name in connection_headers {
        headers.remove(name);
    }
    headers.remove(CONNECTION);
    headers.remove(HeaderName::from_static("keep-alive"));
    headers.remove(TRANSFER_ENCODING);
    headers.remove(UPGRADE);
    headers.remove(TE);
    headers.remove(TRAILER);
    headers.remove(PROXY_AUTHENTICATE);
    headers.remove(PROXY_AUTHORIZATION);
    headers.remove(HOST);
}

pub(crate) fn build_upstream_headers(
    request_headers: &HeaderMap,
    body_len: usize,
    upstream_secret: &str,
) -> HeaderMap {
    let mut headers = build_common_upstream_headers(request_headers, body_len);
    copy_allowed_upstream_header_by_name(request_headers, &mut headers, "openai-beta");
    copy_allowed_upstream_header_by_name(request_headers, &mut headers, "openai-organization");
    copy_allowed_upstream_header_by_name(request_headers, &mut headers, "openai-project");
    if let Ok(value) = hyper::header::HeaderValue::from_str(&format!("Bearer {upstream_secret}")) {
        headers.insert(AUTHORIZATION, value);
    }
    headers
}

fn build_upstream_headers_for(
    protocol: ProtocolPlan,
    request_headers: &HeaderMap,
    body_len: usize,
    upstream_secret: &str,
) -> HeaderMap {
    let mut headers = build_common_upstream_headers(request_headers, body_len);
    if protocol.upstream_api_format == ApiFormat::AnthropicMessages {
        let version = request_headers
            .get("anthropic-version")
            .cloned()
            .or_else(|| HeaderValue::from_str(crate::anthropic::VERSION).ok());
        if let Some(version) = version {
            headers.insert(HeaderName::from_static("anthropic-version"), version);
        }
        copy_allowed_upstream_header_by_name(request_headers, &mut headers, "anthropic-beta");
        crate::anthropic::apply_upstream_auth(&mut headers, upstream_secret);
    } else if protocol.upstream_api_format == ApiFormat::Gemini {
        copy_allowed_upstream_header_by_name(request_headers, &mut headers, "x-goog-api-client");
        crate::gemini::apply_upstream_auth(&mut headers, upstream_secret);
    } else {
        copy_allowed_upstream_header_by_name(request_headers, &mut headers, "openai-beta");
        copy_allowed_upstream_header_by_name(request_headers, &mut headers, "openai-organization");
        copy_allowed_upstream_header_by_name(request_headers, &mut headers, "openai-project");
        if let Ok(value) = HeaderValue::from_str(&format!("Bearer {upstream_secret}")) {
            headers.insert(AUTHORIZATION, value);
        }
    }
    headers
}

fn build_common_upstream_headers(request_headers: &HeaderMap, body_len: usize) -> HeaderMap {
    let mut headers = HeaderMap::new();
    copy_allowed_upstream_header(request_headers, &mut headers, CONTENT_TYPE);
    copy_allowed_upstream_header(request_headers, &mut headers, ACCEPT);
    copy_allowed_upstream_header_by_name(request_headers, &mut headers, "idempotency-key");
    copy_codex_client_headers(request_headers, &mut headers);
    if let Ok(value) = HeaderValue::from_str(&body_len.to_string()) {
        headers.insert(CONTENT_LENGTH, value);
    }
    headers
}

// Shared by HTTP, native WebSocket, and the WebSocket-to-HTTP bridge. Keep
// protocol metadata separate from credentials, which belong to the selected account.
pub(crate) fn copy_codex_client_headers(from: &HeaderMap, to: &mut HeaderMap) {
    for name in [
        "x-client-request-id",
        "session-id",
        "thread-id",
        "originator",
        "version",
        "x-openai-internal-codex-responses-lite",
        "x-openai-subagent",
        "x-openai-memgen-request",
        "x-openai-internal-codex-residency",
        "x-oai-attestation",
        "x-responsesapi-include-timing-metrics",
    ] {
        copy_allowed_upstream_header_by_name(from, to, name);
    }
    copy_allowed_upstream_headers_by_prefix(from, to, "x-codex-");
    copy_allowed_upstream_header(from, to, USER_AGENT);
}

fn copy_allowed_upstream_header(
    from: &HeaderMap,
    to: &mut HeaderMap,
    name: hyper::header::HeaderName,
) {
    if let Some(value) = from.get(&name) {
        to.insert(name, value.clone());
    }
}

fn copy_allowed_upstream_header_by_name(from: &HeaderMap, to: &mut HeaderMap, name: &'static str) {
    if let Some(value) = from.get(name) {
        to.insert(hyper::header::HeaderName::from_static(name), value.clone());
    }
}

fn copy_allowed_upstream_headers_by_prefix(from: &HeaderMap, to: &mut HeaderMap, prefix: &str) {
    for (name, value) in from {
        if name.as_str().starts_with(prefix) {
            to.append(name.clone(), value.clone());
        }
    }
}

pub(crate) struct ReplayIncomingBody {
    buffered: VecDeque<Frame<Bytes>>,
    buffered_error: Option<hyper::Error>,
    inner: Incoming,
}

enum SseConverter {
    Responses(ChatSseToResponses),
    Messages(ChatSseToMessages),
    MessagesFromResponses(ResponsesSseToMessages),
}

impl SseConverter {
    fn push(&mut self, data: &[u8]) -> Vec<Bytes> {
        match self {
            Self::Responses(converter) => converter.push(data),
            Self::Messages(converter) => converter.push(data),
            Self::MessagesFromResponses(converter) => converter.push(data),
        }
    }

    fn finish(&mut self) -> Vec<Bytes> {
        match self {
            Self::Responses(converter) => converter.finish(),
            Self::Messages(converter) => converter.finish(),
            Self::MessagesFromResponses(converter) => converter.finish(),
        }
    }

    fn fail_stream(&mut self, message: &str) -> Vec<Bytes> {
        match self {
            Self::Responses(converter) => converter.fail_stream(message),
            Self::Messages(converter) => converter.fail_stream(message),
            Self::MessagesFromResponses(converter) => converter.fail_stream(message),
        }
    }

    fn terminal_state(&self) -> Option<bool> {
        match self {
            Self::Responses(converter) => Some(converter.is_terminal()),
            Self::MessagesFromResponses(converter) => Some(converter.is_terminal()),
            Self::Messages(_) => None,
        }
    }
}

pin_project! {
    struct ConvertedSseBody {
        #[pin]
        inner: ReplayIncomingBody,
        converter: SseConverter,
        pending: VecDeque<Bytes>,
        finished: bool,
    }
}

impl ConvertedSseBody {
    fn responses(inner: ReplayIncomingBody, context: ConversionContext, max_bytes: usize) -> Self {
        Self {
            inner,
            converter: SseConverter::Responses(ChatSseToResponses::new(context, max_bytes)),
            pending: VecDeque::new(),
            finished: false,
        }
    }

    fn messages(inner: ReplayIncomingBody, max_bytes: usize) -> Self {
        Self {
            inner,
            converter: SseConverter::Messages(ChatSseToMessages::new(max_bytes)),
            pending: VecDeque::new(),
            finished: false,
        }
    }

    fn messages_from_responses(inner: ReplayIncomingBody, model: &str, max_bytes: usize) -> Self {
        Self {
            inner,
            converter: SseConverter::MessagesFromResponses(ResponsesSseToMessages::new(
                model, max_bytes,
            )),
            pending: VecDeque::new(),
            finished: false,
        }
    }
}

impl hyper::body::Body for ConvertedSseBody {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let mut this = self.project();
        loop {
            if let Some(data) = this.pending.pop_front() {
                return Poll::Ready(Some(Ok(Frame::data(data))));
            }
            if *this.finished {
                return Poll::Ready(None);
            }
            match this.inner.as_mut().poll_frame(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(frame))) => {
                    if let Some(data) = frame.data_ref() {
                        this.pending.extend(this.converter.push(data));
                        if let Some(terminal) = this.converter.terminal_state() {
                            *this.finished = terminal;
                            if this.pending.is_empty() && !data.is_empty() && !*this.finished {
                                return Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(
                                    b": keep-alive\n\n",
                                )))));
                            }
                        }
                    }
                }
                Poll::Ready(Some(Err(error))) => {
                    this.pending.extend(
                        this.converter
                            .fail_stream(&format!("upstream stream interrupted: {error}")),
                    );
                    *this.finished = true;
                }
                Poll::Ready(None) => {
                    this.pending.extend(this.converter.finish());
                    *this.finished = true;
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.finished && self.pending.is_empty()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::default()
    }
}

impl ReplayIncomingBody {
    fn new(inner: Incoming) -> Self {
        Self {
            buffered: VecDeque::new(),
            buffered_error: None,
            inner,
        }
    }
}

impl hyper::body::Body for ReplayIncomingBody {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        if let Some(frame) = self.buffered.pop_front() {
            return Poll::Ready(Some(Ok(frame)));
        }
        if let Some(error) = self.buffered_error.take() {
            return Poll::Ready(Some(Err(error)));
        }
        Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.buffered.is_empty() && self.buffered_error.is_none() && self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        let buffered_bytes = self
            .buffered
            .iter()
            .filter_map(Frame::data_ref)
            .map(Bytes::len)
            .sum::<usize>() as u64;
        let inner = self.inner.size_hint();
        let mut hint = SizeHint::new();
        hint.set_lower(inner.lower().saturating_add(buffered_bytes));
        if let Some(upper) = inner
            .upper()
            .and_then(|value| value.checked_add(buffered_bytes))
        {
            hint.set_upper(upper);
        }
        hint
    }
}

/// Peek before committing downstream headers; every inspected frame remains replayable.
async fn encrypted_content_rejected(
    response: &mut Response<ReplayIncomingBody>,
    timeout: std::time::Duration,
) -> bool {
    let is_sse = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("text/event-stream"));
    if response.status() != StatusCode::BAD_REQUEST && !(response.status().is_success() && is_sse) {
        return false;
    }
    let body = response.body_mut();
    let mut inspected = VecDeque::new();
    let mut parser = crate::response_events::SseDecoder::default();
    let mut capture = BytesMut::new();
    let read = async {
        loop {
            let frame = match body.frame().await {
                Some(Ok(frame)) => frame,
                Some(Err(error)) => {
                    body.buffered_error = Some(error);
                    return false;
                }
                None => {
                    if is_sse {
                        let events = parser.finish();
                        return parser.error.is_none()
                            && events.len() == 1
                            && crate::encrypted_content::rejection_without_output(&events[0]);
                    }
                    return serde_json::from_slice::<Value>(&capture).is_ok_and(|value| {
                        crate::encrypted_content::rejection_without_output(&value)
                    });
                }
            };
            let data = frame.data_ref().cloned();
            inspected.push_back(frame);
            if let Some(data) = data {
                if capture.len().saturating_add(data.len())
                    > crate::response_events::MAX_EVENT_BYTES
                {
                    return false;
                }
                capture.extend_from_slice(&data);
                if is_sse {
                    let events = parser.push_bytes(&data);
                    if parser.error.is_some() {
                        return false;
                    }
                    if !events.is_empty() {
                        // Once any other event arrives the normal streaming path takes ownership.
                        return events.len() == 1
                            && crate::encrypted_content::rejection_without_output(&events[0]);
                    }
                }
            }
        }
    };
    let rejected = time::timeout(timeout, read).await.unwrap_or(false);
    inspected.append(&mut body.buffered);
    body.buffered = inspected;
    rejected
}

/// Preserve retryable error bodies and avoid issuing another request after observed usage.
async fn retry_body_has_usage(
    body: &mut ReplayIncomingBody,
    api_format: &'static str,
    strict_responses_usage: bool,
    is_sse: bool,
    timeout: std::time::Duration,
) -> bool {
    let mut capture = UsageCaptureBuffer::new(crate::response_events::MAX_EVENT_BYTES, 32 * 1024);
    let mut parser = SseParser::new(api_format);
    parser.strict_responses_usage = strict_responses_usage;
    let mut inspected = VecDeque::new();
    let read = async {
        loop {
            match body.frame().await {
                Some(Ok(frame)) => {
                    if let Some(data) = frame.data_ref() {
                        capture.push(data);
                        if is_sse {
                            parser.push_bytes(data);
                        }
                    }
                    inspected.push_back(frame);
                    // Stop examining oversized responses, leaving the rest for the reader task.
                    if capture.is_truncated() {
                        return true;
                    }
                }
                Some(Err(error)) => {
                    body.buffered_error = Some(error);
                    return true;
                }
                None => {
                    if is_sse {
                        parser.finish();
                        return parser.observation.usage.is_some();
                    }
                    let usage = if strict_responses_usage {
                        extract_reported_responses_usage(&capture)
                    } else {
                        extract_usage_from_capture(api_format, &capture)
                    };
                    return usage.is_some();
                }
            }
        }
    };
    let has_usage = time::timeout(timeout, read).await.unwrap_or(true);
    inspected.append(&mut body.buffered);
    body.buffered = inspected;
    has_usage
}

async fn preflight_sse(
    mut inner: ReplayIncomingBody,
    api_format: &'static str,
    strict_responses_usage: bool,
    timeout: std::time::Duration,
    max_bytes: usize,
    observed_service_tier: &mut Option<String>,
) -> Result<ReplayIncomingBody, String> {
    let preflight = async {
        let mut parser = SseParser::new(api_format);
        parser.strict_responses_usage = strict_responses_usage;
        let mut buffered = VecDeque::new();
        let mut buffered_bytes = 0usize;
        loop {
            let Some(frame) = inner.frame().await else {
                let parsed = parser.finish();
                *observed_service_tier = parser.observation.service_tier.clone();
                if parsed.saw_valid_event
                    || parsed.usage.is_some()
                    || parser.non_retryable_terminal()
                {
                    buffered.append(&mut inner.buffered);
                    return Ok(ReplayIncomingBody {
                        buffered,
                        buffered_error: inner.buffered_error,
                        inner: inner.inner,
                    });
                }
                return Err("upstream SSE ended before its first valid event".to_string());
            };
            let frame = frame.map_err(|error| {
                format!("upstream SSE failed before its first valid event: {error}")
            })?;
            if let Some(data) = frame.data_ref() {
                buffered_bytes = buffered_bytes.saturating_add(data.len());
                if buffered_bytes > max_bytes {
                    buffered.push_back(frame);
                    buffered.append(&mut inner.buffered);
                    return Ok(ReplayIncomingBody {
                        buffered,
                        buffered_error: inner.buffered_error,
                        inner: inner.inner,
                    });
                }
                let parsed = parser.push_bytes(data);
                *observed_service_tier = parser.observation.service_tier.clone();
                if parsed.saw_error_event
                    && !parsed.saw_valid_event
                    && parsed.usage.is_none()
                    && !parser.non_retryable_terminal()
                {
                    return Err(
                        "upstream SSE returned an error before its first valid event".to_string(),
                    );
                }
                buffered.push_back(frame);
                if parsed.saw_valid_event
                    || parsed.usage.is_some()
                    || parser.non_retryable_terminal()
                {
                    buffered.append(&mut inner.buffered);
                    return Ok(ReplayIncomingBody {
                        buffered,
                        buffered_error: inner.buffered_error,
                        inner: inner.inner,
                    });
                }
            } else {
                buffered.push_back(frame);
            }
        }
    };

    time::timeout(timeout, preflight).await.map_err(|_| {
        format!(
            "upstream SSE did not produce a valid event within {} ms",
            timeout.as_millis()
        )
    })?
}

#[derive(Clone)]
struct TapConfig {
    api_key_id: i64,
    db: crate::db::Database,
    _key_usage_permit: Option<ApiKeyUsagePermit>,
    log_enabled: bool,
    provider_id: Option<i64>,
    endpoint_id: Option<i64>,
    upstream_key_id: Option<i64>,
    api_format: &'static str,
    upstream_api_format: &'static str,
    model: Option<String>,
    upstream_model: String,
    http_status: Option<i32>,
    t_stream_ms: Option<i64>,
    start: Instant,
    attempt_start: Instant,
    is_sse: bool,
    raw_responses_usage: bool,
    price: Option<PriceVersion>,
    usage_capture_bytes: usize,
    usage_capture_tail_bytes: usize,
    provider: UpstreamProvider,
    metrics: std::sync::Arc<crate::metrics::Metrics>,
    affinity: std::sync::Arc<crate::affinity::AffinityBook>,
    affinity_identity: Option<AffinityIdentity>,
    affinity_binding: Option<AffinityBinding>,
    affinity_should_migrate: bool,
    routing_trace: SharedRoutingTrace,
    codex_state: Option<SharedState>,
    read_timeout: std::time::Duration,
    first_read_deadline: time::Instant,
    stream_max_deadline: time::Instant,
    client_duration_ms: Option<i64>,
    terminal_observed: bool,
    requested_reasoning_effort: Option<String>,
    upstream_reasoning_effort: Option<String>,
    requested_service_tier: Option<String>,
    upstream_service_tier: Option<String>,
    service_tier: Option<String>,
    conversion_mode: Option<&'static str>,
}

struct TapFinalizeInputs<'a> {
    ttft_source: Option<String>,
    first_byte_ms: Option<i64>,
    first_token_ms: Option<i64>,
    usage: &'a mut Usage,
    usage_observed: &'a mut bool,
    reported_usage: Option<Option<Usage>>,
    error_type: &'a Option<String>,
    error_message: &'a Option<String>,
    capture: &'a UsageCaptureBuffer,
}

type ProxyTapFrame = (
    Result<Frame<Bytes>, std::io::Error>,
    Option<oneshot::Sender<()>>,
);

struct ProxyTapBody {
    receiver: mpsc::Receiver<ProxyTapFrame>,
}

impl ProxyTapBody {
    fn new<B>(
        inner: B,
        cfg: TapConfig,
        telemetry_permit: Option<mpsc::OwnedPermit<TelemetryEvent>>,
        reservation: UpstreamAttemptReservation,
    ) -> Self
    where
        B: hyper::body::Body<Data = Bytes> + Send + 'static,
        B::Error: std::fmt::Display + Send,
    {
        Self::with_timeout_handler(inner, cfg, telemetry_permit, reservation, |_, _| Vec::new())
    }

    fn with_timeout_handler<B>(
        inner: B,
        cfg: TapConfig,
        telemetry_permit: Option<mpsc::OwnedPermit<TelemetryEvent>>,
        reservation: UpstreamAttemptReservation,
        on_timeout: impl FnOnce(Pin<&mut B>, &str) -> Vec<Bytes> + Send + 'static,
    ) -> Self
    where
        B: hyper::body::Body<Data = Bytes> + Send + 'static,
        B::Error: std::fmt::Display + Send,
    {
        Self::with_handlers(
            inner,
            cfg,
            telemetry_permit,
            reservation,
            on_timeout,
            |_| None,
        )
    }

    fn with_handlers<B>(
        inner: B,
        mut cfg: TapConfig,
        mut telemetry_permit: Option<mpsc::OwnedPermit<TelemetryEvent>>,
        reservation: UpstreamAttemptReservation,
        on_timeout: impl FnOnce(Pin<&mut B>, &str) -> Vec<Bytes> + Send + 'static,
        read_reported_usage: impl FnOnce(Pin<&mut B>) -> Option<Option<Usage>> + Send + 'static,
    ) -> Self
    where
        B: hyper::body::Body<Data = Bytes> + Send + 'static,
        B::Error: std::fmt::Display + Send,
    {
        // The reader owns settlement and survives dropping the downstream response body.
        let (sender, receiver) = mpsc::channel(8);
        tokio::spawn(async move {
            let mut inner = Box::pin(inner);
            let mut reservation = Some(reservation);
            let mut first_byte_ms = None;
            let mut first_token_ms = None;
            let mut usage = Usage::default();
            let mut usage_observed = false;
            let mut error_type = None;
            let mut error_message = None;
            let mut capture = UsageCaptureBuffer::new(
                cfg.usage_capture_bytes
                    .max(crate::response_events::MAX_EVENT_BYTES),
                cfg.usage_capture_tail_bytes,
            );
            let mut sse = cfg.is_sse.then(|| {
                let mut parser = SseParser::new(if cfg.raw_responses_usage {
                    cfg.upstream_api_format
                } else {
                    cfg.api_format
                });
                parser.strict_responses_usage = cfg.raw_responses_usage;
                parser
            });
            let mut disconnected_at: Option<time::Instant> = None;
            let mut terminal_handoff = None;
            let mut preflight_complete = !cfg.is_sse;
            let mut read_deadline = cfg.first_read_deadline.min(cfg.stream_max_deadline);
            loop {
                let deadline = disconnected_at
                    .map(|at| (at + crate::response_events::DISCONNECT_GRACE).min(read_deadline))
                    .unwrap_or(read_deadline)
                    .min(cfg.stream_max_deadline);
                let frame = tokio::select! {
                    biased;
                    _ = sender.closed(), if disconnected_at.is_none() => {
                        disconnected_at = Some(time::Instant::now());
                        cfg.client_duration_ms = Some(cfg.start.elapsed().as_millis() as i64);
                        if sse.as_ref().is_some_and(|parser| parser.observation.terminal) {
                            break;
                        }
                        continue;
                    }
                    result = time::timeout_at(deadline, inner.frame()) => result,
                };
                match frame {
                    Ok(Some(Ok(frame))) => {
                        if let Some(data) = frame.data_ref() {
                            first_byte_ms
                                .get_or_insert_with(|| cfg.start.elapsed().as_millis() as i64);
                            if let Some(parser) = sse.as_mut() {
                                let out = parser.push_bytes(data);
                                preflight_complete |= out.saw_valid_event
                                    || out.usage.is_some()
                                    || parser.non_retryable_terminal();
                                if out.saw_first_token {
                                    first_token_ms.get_or_insert_with(|| {
                                        cfg.start.elapsed().as_millis() as i64
                                    });
                                }
                                if out.saw_error_event {
                                    error_type = Some("upstream_stream_error".into());
                                    error_message = Some("upstream returned a failed, incomplete or cancelled response".into());
                                }
                            } else {
                                capture.push(data);
                            }
                        }
                        if preflight_complete {
                            read_deadline = (time::Instant::now() + cfg.read_timeout)
                                .min(cfg.stream_max_deadline);
                        }
                        if disconnected_at.is_none() {
                            let terminal_ack = if terminal_handoff.is_none()
                                && sse
                                    .as_ref()
                                    .is_some_and(|parser| parser.observation.terminal)
                            {
                                let (ack, received) = oneshot::channel();
                                terminal_handoff = Some(received);
                                Some(ack)
                            } else {
                                None
                            };
                            if sender.send((Ok(frame), terminal_ack)).await.is_err() {
                                disconnected_at = Some(time::Instant::now());
                                cfg.client_duration_ms =
                                    Some(cfg.start.elapsed().as_millis() as i64);
                            }
                        }
                        if sse
                            .as_ref()
                            .is_some_and(|parser| parser.observation.terminal)
                            && disconnected_at.is_some()
                        {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Ok(Some(Err(error))) => {
                        error_type = Some("upstream_body_error".into());
                        error_message = Some(error.to_string());
                        let _ = sender
                            .send((Err(std::io::Error::other(error.to_string())), None))
                            .await;
                        break;
                    }
                    Err(_) => {
                        let stream_limit_reached = time::Instant::now() >= cfg.stream_max_deadline;
                        let (kind, message) = if stream_limit_reached {
                            (
                                "upstream_stream_timeout",
                                format!(
                                    "upstream stream exceeded the maximum duration of {}s",
                                    cfg.stream_max_deadline
                                        .saturating_duration_since(time::Instant::from_std(
                                            cfg.start
                                        ),)
                                        .as_secs()
                                ),
                            )
                        } else {
                            (
                                "upstream_timeout",
                                "upstream body read deadline exceeded".to_string(),
                            )
                        };
                        error_type = Some(kind.into());
                        error_message = Some(message.clone());
                        if disconnected_at.is_none() {
                            let terminal = on_timeout(inner.as_mut(), &message);
                            if terminal.is_empty() {
                                let _ = sender
                                    .send((Err(std::io::Error::other(message)), None))
                                    .await;
                            } else {
                                for data in terminal {
                                    if sender.send((Ok(Frame::data(data)), None)).await.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                        break;
                    }
                }
            }
            if let Some(parser) = sse.as_mut() {
                let out = parser.finish();
                if out.saw_first_token {
                    first_token_ms.get_or_insert_with(|| cfg.start.elapsed().as_millis() as i64);
                }
                if out.saw_error_event {
                    error_type = Some("upstream_stream_error".into());
                    error_message =
                        Some("upstream returned a failed, incomplete or cancelled response".into());
                }
                if let Some(observed) = parser.observation.usage {
                    usage = observed;
                    usage_observed = true;
                }
                cfg.service_tier = parser.observation.service_tier.clone();
                if let Some((status, kind, message)) = &parser.terminal_result {
                    cfg.http_status = Some(status.as_u16() as i32);
                    error_type = kind.clone();
                    error_message = message.clone();
                    cfg.terminal_observed = true;
                }
                if let Some(reason) = &parser.decoder.error {
                    cfg.routing_trace
                        .lock()
                        .attempts
                        .push(serde_json::json!({"parsing_error": reason}));
                }
            } else if let Ok(value) = serde_json::from_slice::<Value>(&capture.to_vec()) {
                cfg.service_tier = crate::response_events::service_tier(&value);
                if cfg.api_format == "responses"
                    && crate::response_events::is_terminal_response_event(&value)
                {
                    let (status, kind, message) = crate::response_events::terminal_status(&value);
                    cfg.http_status = Some(status.as_u16() as i32);
                    error_type = kind;
                    error_message = message;
                    cfg.terminal_observed = true;
                }
            }
            let terminal_handed_off =
                terminal_handoff.is_some_and(|mut ack| ack.try_recv().is_ok());
            if disconnected_at.is_some() && !terminal_handed_off {
                error_type = Some("client_disconnected".into());
                error_message =
                    Some("client disconnected; upstream metering collection finished".into());
            }
            finalize_tap(
                &cfg,
                &mut telemetry_permit,
                &mut reservation,
                TapFinalizeInputs {
                    ttft_source: sse
                        .as_ref()
                        .and_then(|p| p.observation.first_output_kind)
                        .map(str::to_owned),
                    first_byte_ms,
                    first_token_ms,
                    usage: &mut usage,
                    usage_observed: &mut usage_observed,
                    reported_usage: read_reported_usage(inner.as_mut()),
                    error_type: &error_type,
                    error_message: &error_message,
                    capture: &capture,
                },
            )
            .await;
            drop(sse);
            drop(capture);
            drop(inner);
            drop(cfg);
            util::maybe_trim_allocator_memory(1_000);
        });
        Self { receiver }
    }
}
impl hyper::body::Body for ProxyTapBody {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        self.receiver.poll_recv(cx).map(|next| {
            next.map(|(frame, terminal_ack)| {
                if let Some(ack) = terminal_ack {
                    let _ = ack.send(());
                }
                frame
            })
        })
    }
}

async fn finalize_tap(
    cfg: &TapConfig,
    telemetry_permit: &mut Option<mpsc::OwnedPermit<TelemetryEvent>>,
    reservation: &mut Option<UpstreamAttemptReservation>,
    inputs: TapFinalizeInputs<'_>,
) {
    if let Some(reported) = inputs.reported_usage {
        *inputs.usage = reported.unwrap_or_default();
        *inputs.usage_observed = reported.is_some();
    } else if !cfg.is_sse && !inputs.capture.is_empty() {
        let observed = if cfg.raw_responses_usage {
            extract_reported_responses_usage(inputs.capture)
        } else {
            extract_usage_from_capture(cfg.api_format, inputs.capture)
        };
        if let Some(usage) = observed {
            *inputs.usage = usage;
            *inputs.usage_observed = true;
        }
    }

    let pricing = evaluate_price_with_multiplier(
        inputs.usage,
        *inputs.usage_observed,
        cfg.price.as_ref(),
        cfg.provider.cost_multiplier,
    );
    settle_api_key_usage(
        &cfg.db,
        cfg.api_key_id,
        *inputs.usage,
        *inputs.usage_observed,
        pricing.cost,
    )
    .await;
    let now_ms = util::now_ms();
    let disconnected = inputs.error_type.as_deref() == Some("client_disconnected");
    // A gateway-enforced stream duration is not evidence that the upstream is
    // unhealthy; settle it neutrally so it cannot open the breaker.
    let stream_limited = inputs.error_type.as_deref() == Some("upstream_stream_timeout");
    let origin = if disconnected {
        OutcomeOrigin::Gateway
    } else if cfg.terminal_observed {
        OutcomeOrigin::UpstreamEvent
    } else if inputs.error_type.is_some() {
        OutcomeOrigin::LocalTransport
    } else {
        OutcomeOrigin::UpstreamResponse
    };
    let captured_error = if origin == OutcomeOrigin::UpstreamResponse
        && cfg.http_status.is_some_and(|status| status >= 400)
        && !inputs.capture.is_truncated()
    {
        upstream_error_details(&inputs.capture.to_vec())
    } else {
        None
    };
    if let (Some(state), Some(key_id), Some(status)) = (
        cfg.codex_state.as_ref(),
        cfg.upstream_key_id,
        cfg.http_status,
    ) {
        let captured = inputs.capture.to_vec();
        if status == StatusCode::FORBIDDEN.as_u16() as i32
            && crate::codex_oauth::is_account_forbidden_error(&captured)
        {
            let state = state.clone();
            tokio::spawn(async move {
                let _ = state
                    .db
                    .update_codex_auth_status(
                        key_id,
                        crate::codex_oauth::AUTH_STATUS_FORBIDDEN,
                        Some("Codex entitlement or workspace access was denied"),
                        util::now_ms(),
                    )
                    .await;
                state.caches.upstream.invalidate();
            });
        }
        if matches!(status, 402 | 429)
            && let Some(reset_at_ms) =
                crate::codex_oauth::quota_reset_hint_from_error(&captured, now_ms)
        {
            // A reset hint can point at a window that is days away. Re-probe
            // instead of blocking routing until that deadline: the operator can
            // restore quota at any time.
            let until = crate::codex_oauth::cap_quota_block(
                now_ms,
                reset_at_ms,
                state.config.codex_quota_block_cap_ms,
            );
            state.quota.set_cooldown_until(key_id, until, now_ms);
            // Header-derived cooldowns may already be longer than the probe window.
            state.quota.clamp_cooldown(key_id, until);
            state.upstream_key_health.clamp_open_until(key_id, until);
        }
    }
    let error_type = inputs
        .error_type
        .clone()
        .or_else(|| captured_error.as_ref().map(|details| details.0.clone()));
    let error_message = inputs
        .error_message
        .clone()
        .or_else(|| captured_error.and_then(|details| details.1));
    let scope = {
        let body_scope = classify_failure_scope_with_body(cfg.http_status, origin, inputs.capture);
        if body_scope == FailureScope::Provider {
            classify_failure_scope_with_details(
                cfg.http_status,
                origin,
                error_type.as_deref(),
                error_message.as_deref(),
            )
        } else {
            body_scope
        }
    };
    let observed_latency_ms = inputs
        .first_byte_ms
        .or(inputs.first_token_ms)
        .or(cfg.t_stream_ms)
        .or_else(|| Some(cfg.start.elapsed().as_millis() as i64));
    if let Some(reservation) = reservation.take() {
        let mut reservation = reservation;
        if disconnected || stream_limited {
            reservation.neutral();
        } else {
            reservation.finish_with_scope(
                AttemptOutcome {
                    status: cfg.http_status,
                    origin,
                    error_type: error_type.as_deref(),
                    error_message: error_message.as_deref(),
                    observed_latency_ms,
                },
                scope,
                &cfg.metrics,
            );
        }
    }
    if scope == FailureScope::Success {
        if let (Some(identity), Some(binding)) =
            (cfg.affinity_identity.as_ref(), cfg.affinity_binding)
        {
            let effective_key_id = provider_binds_key_affinity(&cfg.provider)
                .then_some(cfg.upstream_key_id)
                .flatten();
            let resolved_target = AffinityBinding {
                provider_id: cfg.provider.id,
                upstream_key_id: effective_key_id,
                endpoint_id: cfg.endpoint_id,
                generation: binding.generation,
                confirmed: binding.confirmed,
            };
            if binding.provider_id == resolved_target.provider_id
                && binding.upstream_key_id == resolved_target.upstream_key_id
                && binding.endpoint_id == resolved_target.endpoint_id
            {
                if binding.confirmed {
                    let _ = cfg.affinity.refresh_if_target(identity, binding, now_ms);
                } else {
                    let _ = cfg.affinity.confirm(identity, binding, now_ms);
                }
            } else if cfg.affinity_should_migrate {
                cfg.affinity.migrate_target(
                    identity,
                    cfg.provider.id,
                    effective_key_id,
                    cfg.endpoint_id,
                    now_ms,
                );
                cfg.metrics.record_affinity_migration();
            }
        }
    } else if scope.should_avoid_affinity_immediately()
        && !stream_limited
        && let Some(identity) = cfg.affinity_identity.as_ref()
    {
        cfg.affinity.mark_provider_failed(
            identity,
            cfg.provider.id,
            now_ms,
            std::time::Duration::from_millis(cfg.provider.circuit_breaker_open_ms.max(1) as u64),
        );
    }
    let duration_ms = cfg
        .client_duration_ms
        .or_else(|| Some(cfg.start.elapsed().as_millis() as i64));
    {
        let mut trace = cfg.routing_trace.lock();
        if trace.attempts.len() < 40 {
            trace.attempts.push(serde_json::json!({
                "provider_id": cfg.provider_id,
                "endpoint_id": cfg.endpoint_id,
                "upstream_key_id": cfg.upstream_key_id,
                "upstream_model": cfg.upstream_model,
                "upstream_api_format": cfg.upstream_api_format,
                "conversion_mode": cfg.conversion_mode,
                "status": cfg.http_status,
                "error_type": error_type.as_deref(),
                "duration_ms": cfg.attempt_start.elapsed().as_millis() as i64,
            }));
        }
        trace.terminal = Some(serde_json::json!({
            "status": cfg.http_status,
            "error_type": error_type.as_deref(),
        }));
    }
    cfg.metrics.record_request_str(
        cfg.api_format,
        RequestMetric {
            http_status: cfg.http_status,
            error_type: error_type.as_deref(),
            duration_ms,
            usage: *inputs.usage,
            pricing,
        },
    );

    let event = TelemetryEvent {
        id: None,
        api_key_id: cfg.api_key_id,
        log_enabled: cfg.log_enabled,
        provider_id: cfg.provider_id,
        endpoint_id: cfg.endpoint_id,
        upstream_key_id: cfg.upstream_key_id,
        api_format: cfg.api_format,
        upstream_api_format: Some(cfg.upstream_api_format),
        model: cfg.model.clone(),
        http_status: cfg.http_status,
        error_type,
        error_message,
        t_stream_ms: cfg.t_stream_ms,
        t_first_byte_ms: inputs.first_byte_ms,
        t_first_token_ms: inputs.first_token_ms,
        duration_ms,
        usage: *inputs.usage,
        usage_observed: *inputs.usage_observed,
        price_version_id: cfg.price.as_ref().map(|price| price.id),
        price_tier_index: pricing.tier_index,
        time_ms: util::now_ms(),
        span_kind: "request",
        transport: "http",
        parent_id: None,
        ws_session_id: None,
        ttft_source: inputs.ttft_source,
        requested_reasoning_effort: cfg.requested_reasoning_effort.clone(),
        upstream_reasoning_effort: cfg.upstream_reasoning_effort.clone(),
        requested_service_tier: cfg.requested_service_tier.clone(),
        upstream_service_tier: cfg.upstream_service_tier.clone(),
        service_tier: cfg.service_tier.clone(),
        routing_trace: Some(routing_trace_value(&cfg.routing_trace)),
    };

    let Some(permit) = telemetry_permit.take() else {
        return;
    };
    let _ = permit.send(event);
}

struct UsageCaptureBuffer {
    head: BytesMut,
    tail: BytesMut,
    total_seen: usize,
    head_limit: usize,
    tail_limit: usize,
}

impl UsageCaptureBuffer {
    fn new(max_bytes: usize, tail_bytes: usize) -> Self {
        let max_bytes = max_bytes.max(1);
        let tail_limit = tail_bytes.min(max_bytes);
        let head_limit = max_bytes - tail_limit;
        Self {
            head: BytesMut::with_capacity(head_limit.min(8 * 1024)),
            tail: BytesMut::with_capacity(tail_limit.min(8 * 1024)),
            total_seen: 0,
            head_limit,
            tail_limit,
        }
    }

    fn push(&mut self, data: &Bytes) {
        let mut remaining = data.as_ref();
        self.total_seen = self.total_seen.saturating_add(remaining.len());

        if self.head.len() < self.head_limit {
            let take = (self.head_limit - self.head.len()).min(remaining.len());
            self.head.extend_from_slice(&remaining[..take]);
            remaining = &remaining[take..];
        }

        self.push_tail(remaining);
    }

    fn push_tail(&mut self, bytes: &[u8]) {
        if self.tail_limit == 0 || bytes.is_empty() {
            return;
        }

        if bytes.len() >= self.tail_limit {
            self.tail.clear();
            self.tail
                .extend_from_slice(&bytes[bytes.len() - self.tail_limit..]);
            return;
        }

        self.tail.extend_from_slice(bytes);
        if self.tail.len() > self.tail_limit {
            let overflow = self.tail.len() - self.tail_limit;
            let _ = self.tail.split_to(overflow);
        }
    }

    fn is_empty(&self) -> bool {
        self.head.is_empty() && self.tail.is_empty()
    }

    fn is_truncated(&self) -> bool {
        self.total_seen > self.head_limit.saturating_add(self.tail_limit)
    }

    fn to_vec(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.head.len() + self.tail.len());
        out.extend_from_slice(&self.head);
        out.extend_from_slice(&self.tail);
        out
    }
}

async fn peek_replay_body_bytes(
    body: &mut ReplayIncomingBody,
    max_bytes: usize,
    timeout: std::time::Duration,
) -> Vec<u8> {
    let mut collected = body
        .buffered
        .iter()
        .filter_map(Frame::data_ref)
        .flat_map(|bytes| bytes.iter().copied())
        .collect::<Vec<_>>();
    if collected.len() >= max_bytes || body.buffered_error.is_some() {
        return collected;
    }
    let _ = time::timeout(timeout, async {
        while collected.len() < max_bytes {
            match body.inner.frame().await {
                Some(Ok(frame)) => {
                    if let Some(data) = frame.data_ref() {
                        let remaining = max_bytes.saturating_sub(collected.len());
                        collected.extend_from_slice(&data[..data.len().min(remaining)]);
                    }
                    body.buffered.push_back(frame);
                }
                Some(Err(err)) => {
                    body.buffered_error = Some(err);
                    break;
                }
                None => break,
            }
        }
    })
    .await;
    collected
}

fn error_rejects_injected_include_usage(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body).to_ascii_lowercase();
    (text.contains("include_usage") || text.contains("stream_options"))
        && (text.contains("unknown")
            || text.contains("unsupported")
            || text.contains("unrecognized")
            || text.contains("extra_forbidden")
            || text.contains("not permitted")
            || text.contains("invalid"))
}

pub(crate) fn classify_failure_scope_with_details(
    status: Option<i32>,
    origin: OutcomeOrigin,
    error_type: Option<&str>,
    error_message: Option<&str>,
) -> FailureScope {
    let base = classify_failure_scope(status, origin);
    if origin == OutcomeOrigin::LocalTransport {
        return base;
    }
    if matches!(base, FailureScope::Provider | FailureScope::Client)
        && let Some(inferred) =
            crate::response_events::classify_error_code_and_message(error_type, None, error_message)
    {
        let refined = classify_failure_scope(Some(inferred.as_u16() as i32), origin);
        if base == FailureScope::Client {
            if refined == FailureScope::Model {
                return FailureScope::Model;
            }
        } else if refined != FailureScope::Provider {
            return refined;
        }
    }
    base
}

fn classify_response_scope_with_bytes(
    status: Option<i32>,
    origin: OutcomeOrigin,
    body: &[u8],
) -> FailureScope {
    let scope = classify_failure_scope(status, origin);
    if origin == OutcomeOrigin::LocalTransport || body.is_empty() {
        return scope;
    }
    if upstream_error_is_model_scoped(body) {
        return FailureScope::Model;
    }
    if scope == FailureScope::Provider
        && let Some((kind, message)) = upstream_error_details(body)
    {
        let refined = classify_failure_scope_with_details(
            status,
            origin,
            Some(kind.as_str()),
            message.as_deref(),
        );
        if refined != FailureScope::Provider {
            return refined;
        }
    }
    scope
}

fn classify_failure_scope_with_body(
    status: Option<i32>,
    origin: OutcomeOrigin,
    capture: &UsageCaptureBuffer,
) -> FailureScope {
    let scope = classify_failure_scope(status, origin);
    if !matches!(scope, FailureScope::Provider | FailureScope::Client)
        || origin == OutcomeOrigin::LocalTransport
        || capture.is_truncated()
    {
        return scope;
    }

    let body = capture.to_vec();
    if scope == FailureScope::Client {
        if upstream_error_is_model_scoped(&body) {
            return FailureScope::Model;
        }
        return scope;
    }
    classify_response_scope_with_bytes(status, origin, &body)
}

fn upstream_error_is_model_scoped(body: &[u8]) -> bool {
    upstream_error_details(body).is_some_and(|(kind, message)| {
        let lower_kind = kind.trim().to_ascii_lowercase();
        let lower_msg = message.as_deref().unwrap_or_default().to_ascii_lowercase();
        matches!(
            lower_kind.as_str(),
            "model_not_found"
                | "invalid_model"
                | "unsupported_model"
                | "model_not_supported"
                | "not_found_error"
        ) || (lower_kind == "not_found"
            && (lower_msg.contains("models/") || lower_msg.contains("model")))
            || lower_msg.contains("model is not supported")
            || lower_msg.contains("does not support model")
            || (lower_msg.contains("model")
                && lower_msg.contains("does not exist or you do not have access"))
    })
}

fn upstream_error_details(body: &[u8]) -> Option<(String, Option<String>)> {
    let value = serde_json::from_slice::<Value>(body).ok()?;
    let error = value.get("error").unwrap_or(&value);
    if let Some(message) = error.as_str() {
        return Some(("upstream_error".to_string(), Some(message.to_string())));
    }
    let kind = error
        .get("type")
        .or_else(|| error.get("status"))
        .or_else(|| error.get("code"))
        .and_then(Value::as_str)?
        .trim();
    if kind.is_empty() {
        return None;
    }
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_string);
    Some((kind.to_string(), message))
}

fn extract_reported_responses_usage(capture: &UsageCaptureBuffer) -> Option<Usage> {
    if capture.is_truncated() {
        return None;
    }
    let response = serde_json::from_slice::<Value>(&capture.to_vec()).ok()?;
    reported_event_usage(&response)
}

fn extract_usage_from_capture(
    api_format: &'static str,
    capture: &UsageCaptureBuffer,
) -> Option<Usage> {
    let window = capture.to_vec();
    if !capture.is_truncated()
        && let Ok(v) = serde_json::from_slice::<Value>(&window)
        && let Some(usage) = extract_usage(api_format, &v)
    {
        return Some(usage);
    }

    extract_usage_from_window(api_format, &window)
}

fn extract_usage_from_window(api_format: &'static str, window: &[u8]) -> Option<Usage> {
    let key: &[u8] = if api_format == "gemini" {
        b"\"usageMetadata\""
    } else {
        b"\"usage\""
    };
    let mut search_end = window.len();
    while let Some(key_pos) = rfind_subslice(&window[..search_end], key) {
        if let Some((start, end)) = json_value_span_after_key(window, key_pos, key.len())
            && let Ok(v) = serde_json::from_slice::<Value>(&window[start..end])
            && let Some(usage) = parse_usage_value(api_format, &v)
        {
            return Some(usage);
        }
        search_end = key_pos;
    }
    None
}

fn parse_usage_value(api_format: &'static str, value: &Value) -> Option<Usage> {
    match api_format {
        "chat_completions" => parse_chat_usage(value),
        "responses" => parse_responses_usage(value),
        "messages" => crate::response_events::parse_messages_usage(value),
        "gemini" => crate::gemini::parse_usage(value),
        _ => None,
    }
}

fn rfind_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .rposition(|candidate| candidate == needle)
}

fn json_value_span_after_key(
    input: &[u8],
    key_pos: usize,
    key_len: usize,
) -> Option<(usize, usize)> {
    let mut idx = key_pos.checked_add(key_len)?;
    while idx < input.len() && input[idx].is_ascii_whitespace() {
        idx += 1;
    }
    if input.get(idx).copied()? != b':' {
        return None;
    }
    idx += 1;
    while idx < input.len() && input[idx].is_ascii_whitespace() {
        idx += 1;
    }
    let end = scan_json_value_end(input, idx)?;
    Some((idx, end))
}

fn scan_json_value_end(input: &[u8], start: usize) -> Option<usize> {
    if start >= input.len() {
        return None;
    }
    match input[start] {
        b'{' | b'[' => {
            let mut depth: i32 = 0;
            let mut in_string = false;
            let mut escape = false;
            let mut idx = start;
            while idx < input.len() {
                let byte = input[idx];
                if in_string {
                    if escape {
                        escape = false;
                    } else if byte == b'\\' {
                        escape = true;
                    } else if byte == b'"' {
                        in_string = false;
                    }
                    idx += 1;
                    continue;
                }

                match byte {
                    b'"' => {
                        in_string = true;
                        escape = false;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(idx + 1);
                        }
                    }
                    _ => {}
                }
                idx += 1;
            }
            None
        }
        b'"' => {
            let mut idx = start + 1;
            let mut escape = false;
            while idx < input.len() {
                let byte = input[idx];
                if escape {
                    escape = false;
                } else if byte == b'\\' {
                    escape = true;
                } else if byte == b'"' {
                    return Some(idx + 1);
                }
                idx += 1;
            }
            None
        }
        _ => {
            let mut idx = start;
            while idx < input.len() {
                let byte = input[idx];
                if byte == b',' || byte == b'}' || byte == b']' || byte.is_ascii_whitespace() {
                    break;
                }
                idx += 1;
            }
            Some(idx)
        }
    }
}

#[derive(Default)]
struct SsePushOut {
    saw_first_token: bool,
    saw_valid_event: bool,
    saw_error_event: bool,
    usage: Option<Usage>,
}

struct SseParser {
    api_format: &'static str,
    decoder: crate::response_events::SseDecoder,
    observation: crate::response_events::Observation,
    strict_responses_usage: bool,
    done_first_token: bool,
    terminal_result: Option<(StatusCode, Option<String>, Option<String>)>,
}
impl SseParser {
    fn new(api_format: &'static str) -> Self {
        Self {
            api_format,
            decoder: Default::default(),
            observation: Default::default(),
            strict_responses_usage: false,
            done_first_token: false,
            terminal_result: None,
        }
    }
    fn push_bytes(&mut self, data: &Bytes) -> SsePushOut {
        let need_output_check =
            !self.done_first_token || self.observation.first_output_kind.is_none();
        let events = self.decoder.push_bytes_for_observation(
            data,
            self.strict_responses_usage,
            need_output_check,
        );
        self.observe(events)
    }
    fn non_retryable_terminal(&self) -> bool {
        self.terminal_result
            .as_ref()
            .is_some_and(|(status, _, _)| !should_retry_response_status(status.as_u16() as i32))
    }
    fn finish(&mut self) -> SsePushOut {
        let need_output_check =
            !self.done_first_token || self.observation.first_output_kind.is_none();
        let events = self.decoder.finish_for_observation(need_output_check);
        self.observe(events)
    }
    fn observe(&mut self, events: Vec<Value>) -> SsePushOut {
        let mut out = SsePushOut::default();
        for value in events {
            if self.strict_responses_usage {
                self.observation
                    .observe_with_responses_usage(&value, reported_event_usage(&value));
            } else {
                self.observation.observe(&value);
            }
            let event_type = value.get("type").and_then(Value::as_str);
            let failed = if crate::response_events::is_terminal_response_event(&value) {
                let result = crate::response_events::terminal_status(&value);
                let failed = result.1.is_some();
                self.terminal_result = Some(result);
                failed
            } else {
                event_type.is_some_and(|kind| {
                    kind == "error" || kind.ends_with(".error") || kind.ends_with("_error")
                }) || value.get("error").is_some_and(|error| !error.is_null())
            };
            out.saw_error_event |= failed;
            out.saw_valid_event |= !failed;
            if !self.done_first_token
                && ((self.api_format == "chat_completions" && chat_has_output_delta(&value))
                    || (self.api_format == "responses"
                        && self.observation.first_output_kind.is_some())
                    || (self.api_format == "messages"
                        && self.observation.first_output_kind.is_some())
                    || (self.api_format == "gemini"
                        && self.observation.first_output_kind.is_some()))
            {
                self.observation.first_output_kind.get_or_insert("delta");
                self.done_first_token = true;
                out.saw_first_token = true;
            }
        }
        out.usage = self.observation.usage;
        out
    }
}

fn extract_usage(api_format: &'static str, root: &Value) -> Option<Usage> {
    match api_format {
        "chat_completions" => root.get("usage").and_then(parse_chat_usage),
        "responses" => crate::response_events::event_usage(root),
        "messages" => crate::response_events::parse_messages_usage(root),
        "gemini" => crate::gemini::parse_usage(root),
        _ => None,
    }
}

fn parse_chat_usage(value: &Value) -> Option<Usage> {
    crate::response_events::parse_usage(value)
}
pub(crate) fn parse_responses_usage(value: &Value) -> Option<Usage> {
    crate::response_events::parse_usage(value)
}

fn chat_has_output_delta(v: &Value) -> bool {
    let Some(choices) = v.get("choices").and_then(|c| c.as_array()) else {
        return false;
    };
    choices
        .iter()
        .any(|choice| choice.get("delta").is_some_and(chat_delta_has_output))
}

fn chat_delta_has_output(delta: &Value) -> bool {
    if ["reasoning_content", "reasoning", "refusal"]
        .iter()
        .any(|key| {
            delta
                .get(key)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        })
    {
        return true;
    }
    if delta
        .get("content")
        .and_then(|x| x.as_str())
        .map(|s| !s.is_empty())
        .unwrap_or(false)
    {
        return true;
    }
    if delta
        .get("tool_calls")
        .and_then(|x| x.as_array())
        .map(|calls| {
            calls.iter().any(|call| {
                call.get("function").is_some_and(chat_function_has_output)
                    || call.get("custom").is_some_and(|custom| {
                        custom
                            .get("input")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty())
                    })
            })
        })
        .unwrap_or(false)
    {
        return true;
    }
    delta
        .get("function_call")
        .is_some_and(chat_function_has_output)
}

fn chat_function_has_output(value: &Value) -> bool {
    ["name", "arguments"].iter().any(|field| {
        value
            .get(field)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    })
}

/// Revalidate an existing WebSocket target without touching concurrency or request quotas.
pub(crate) fn ws_target_still_routed(
    snap: &UpstreamSnapshot,
    api_key: &ApiKeyAuth,
    model: &str,
    provider_id: i64,
    upstream_model: &str,
) -> bool {
    api_key.allowed_provider_ids.contains(&provider_id)
        && collect_provider_routes(snap, ApiFormat::Responses, model, false).is_ok_and(
            |(routes, _)| {
                routes.iter().any(|route| {
                    route.provider.id == provider_id && route.upstream_model == upstream_model
                })
            },
        )
}

pub(crate) fn provider_timeout(
    provider: &UpstreamProvider,
    state: &SharedState,
) -> std::time::Duration {
    provider
        .request_timeout_ms
        .map(std::time::Duration::from_millis)
        .unwrap_or(state.config.upstream_request_timeout)
}

#[cfg(test)]
mod tests {
    use super::{
        AttemptOutcome, FailureScope, OutcomeOrigin, ProtocolPlan, ProviderRoute, ProxyOperation,
        RouteDiagnostics, SchedulableProvider, SseParser, UpstreamAttemptReservation,
        UsageCaptureBuffer, build_scheduled_attempts, build_upstream_headers,
        build_upstream_headers_for, chat_has_output_delta, classify_failure_scope,
        classify_failure_scope_with_body, collect_provider_routes, extract_usage_from_capture,
        parse_chat_usage, parse_responses_usage, provider_protocol_plan,
        responses_websocket_upgrade_required, should_retry_response_status,
        upstream_error_is_model_scoped, upstream_path_and_query, upstream_path_and_query_for_model,
    };
    use crate::cache::upstream_cache::{ProviderModelState, UpstreamSnapshot};
    use crate::health::RuntimeHealthBook;
    use crate::metrics::Metrics;
    use crate::provider_runtime::ProviderRuntimeBook;
    use crate::types::{ApiFormat, UpstreamKey, UpstreamProvider};
    use bytes::Bytes;
    use http_body_util::BodyExt;
    use hyper::StatusCode;
    use hyper::header::{
        ACCEPT, ACCEPT_ENCODING, AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, COOKIE, HeaderName,
        HeaderValue, UPGRADE, USER_AGENT,
    };
    use hyper::http::HeaderMap;
    use serde_json::json;
    use std::collections::HashSet;
    use std::sync::Arc;

    #[test]
    fn sse_ttft_handles_split_completed_output_and_unterminated_final_frame() {
        let mut parser = SseParser::new("responses");
        assert!(
            !parser
                .push_bytes(&Bytes::from_static(
                    b"data: {\"type\":\"response.created\"}\n\n"
                ))
                .saw_first_token
        );
        let data = b"event: response.output_item.done\r\ndata: {\"item\":{\"type\":\"function_call\",\"arguments\":\"{}\"}}";
        for chunk in data.chunks(3) {
            assert!(
                !parser
                    .push_bytes(&Bytes::copy_from_slice(chunk))
                    .saw_first_token
            );
        }
        assert!(parser.finish().saw_first_token);
        assert_eq!(parser.observation.first_output_kind, Some("output_done"));
        assert!(!parser.finish().saw_first_token);
    }

    #[test]
    fn chat_ttft_ignores_role_and_empty_tool_deltas_but_includes_reasoning() {
        for delta in [
            json!({"role":"assistant"}),
            json!({"tool_calls":[{"index":0,"id":"call"}]}),
            json!({"function_call":{}}),
        ] {
            assert!(!chat_has_output_delta(
                &json!({"choices":[{"delta":delta}]})
            ));
        }
        assert!(chat_has_output_delta(
            &json!({"choices":[{"delta":{}},{"delta":{"reasoning_content":"think"}}]})
        ));
        assert!(chat_has_output_delta(
            &json!({"choices":[{"delta":{"tool_calls":[{"function":{"arguments":"{"}}]}}]})
        ));
    }

    #[test]
    fn responses_websocket_without_upgrade_should_return_426() {
        let response = responses_websocket_upgrade_required();

        assert_eq!(response.status(), StatusCode::UPGRADE_REQUIRED);
    }

    #[test]
    fn responses_websocket_without_upgrade_should_advertise_websocket() {
        let response = responses_websocket_upgrade_required();

        assert_eq!(
            response.headers().get(UPGRADE),
            Some(&HeaderValue::from_static("websocket"))
        );
    }

    #[tokio::test]
    async fn responses_websocket_without_upgrade_should_explain_proxy_headers() {
        let body = responses_websocket_upgrade_required()
            .into_body()
            .collect()
            .await
            .expect("response body")
            .to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&body).expect("json body");

        assert_eq!(
            body.get("error").and_then(serde_json::Value::as_str),
            Some(
                "websocket upgrade headers are missing; reverse proxies must forward Upgrade and Connection"
            )
        );
    }

    #[test]
    fn upstream_path_should_remove_gateway_v1_prefix_for_chat() {
        let original = "/v1/chat/completions?trace=true"
            .parse::<hyper::http::uri::PathAndQuery>()
            .expect("path");

        let upstream = upstream_path_and_query(
            Some(&original),
            ProtocolPlan::native(ApiFormat::ChatCompletions),
            ProxyOperation::Generate,
        )
        .expect("upstream path");

        assert_eq!(upstream, "/chat/completions?trace=true");
    }

    #[test]
    fn upstream_path_should_remove_gateway_v1_prefix_for_responses() {
        let original = "/v1/responses?trace=true"
            .parse::<hyper::http::uri::PathAndQuery>()
            .expect("path");

        let upstream = upstream_path_and_query(
            Some(&original),
            ProtocolPlan::native(ApiFormat::Responses),
            ProxyOperation::Generate,
        )
        .expect("upstream path");

        assert_eq!(upstream, "/responses?trace=true");
    }

    #[test]
    fn upstream_path_should_target_chat_when_bridging_responses() {
        let original = "/v1/responses?trace=true"
            .parse::<hyper::http::uri::PathAndQuery>()
            .expect("path");

        let upstream = upstream_path_and_query(
            Some(&original),
            ProtocolPlan::responses_via_chat(),
            ProxyOperation::Generate,
        )
        .expect("upstream path");

        assert_eq!(upstream, "/chat/completions?trace=true");
    }

    #[test]
    fn upstream_path_should_target_messages_and_count_tokens() {
        let original = "/v1/messages?beta=true"
            .parse::<hyper::http::uri::PathAndQuery>()
            .expect("path");
        let messages = upstream_path_and_query(
            Some(&original),
            ProtocolPlan::native(ApiFormat::AnthropicMessages),
            ProxyOperation::Generate,
        )
        .expect("messages path");
        assert_eq!(messages, "/messages?beta=true");
        let count_tokens = upstream_path_and_query(
            Some(&original),
            ProtocolPlan::native(ApiFormat::AnthropicMessages),
            ProxyOperation::CountTokens,
        )
        .expect("count tokens path");
        assert_eq!(count_tokens, "/messages/count_tokens?beta=true");
        let bridged = upstream_path_and_query(
            Some(&original),
            ProtocolPlan::messages_via_chat(),
            ProxyOperation::Generate,
        )
        .expect("converted messages path");
        assert_eq!(bridged, "/chat/completions?beta=true");
    }

    #[test]
    fn responses_count_tokens_requires_official_or_explicitly_enabled_api_base() {
        let protocol = ProtocolPlan::messages_via_responses();
        for base in ["https://api.openai.com", "https://api.openai.com/v1/"] {
            assert!(super::supports_count_tokens(protocol, base, &[]), "{base}");
        }
        for base in [
            "http://api.openai.com/v1",
            "https://api.openai.com/custom",
            "https://api.openai.com.example.org/v1",
        ] {
            assert!(!super::supports_count_tokens(protocol, base, &[]), "{base}");
        }
        let endpoint = "https://compatible.example.org/vendor/v2";
        let allowlist =
            [
                crate::upstream_url::build_upstream_uri(endpoint, "/responses/input_tokens")
                    .unwrap(),
            ];
        assert!(!super::supports_count_tokens(protocol, endpoint, &[]));
        assert!(super::supports_count_tokens(
            protocol,
            &format!("{endpoint}/"),
            &allowlist
        ));
        assert!(!super::supports_count_tokens(
            protocol,
            "https://compatible.example.org/vendor/v3",
            &allowlist
        ));
    }

    #[test]
    fn anthropic_protocol_plan_keeps_messages_native_and_requires_chat_opt_in() {
        let mut snapshot = UpstreamSnapshot::default();
        let mut anthropic = test_provider(1, 10, 1);
        anthropic.provider_type = "anthropic".to_string();
        assert_eq!(
            provider_protocol_plan(
                &snapshot,
                &anthropic,
                ApiFormat::AnthropicMessages,
                "claude-sonnet-4",
                true
            ),
            Some(ProtocolPlan::native(ApiFormat::AnthropicMessages))
        );
        assert_eq!(
            provider_protocol_plan(
                &snapshot,
                &anthropic,
                ApiFormat::ChatCompletions,
                "claude-sonnet-4",
                true
            ),
            None
        );

        let mut compatible = test_provider(2, 10, 1);
        compatible.provider_type = "openai_compatible".to_string();
        assert_eq!(
            provider_protocol_plan(
                &snapshot,
                &compatible,
                ApiFormat::AnthropicMessages,
                "deepseek-v4-flash",
                true
            ),
            None
        );
        snapshot.provider_models_by_provider.insert(
            compatible.id,
            std::collections::HashMap::from([(
                "deepseek-v4-flash".to_string(),
                ProviderModelState {
                    enabled: true,
                    available: true,
                    responses_via_chat_enabled: false,
                    messages_via_chat_enabled: true,
                    messages_via_responses_enabled: false,
                },
            )]),
        );
        assert_eq!(
            provider_protocol_plan(
                &snapshot,
                &compatible,
                ApiFormat::AnthropicMessages,
                "deepseek-v4-flash",
                true
            ),
            Some(ProtocolPlan::messages_via_chat())
        );
    }

    #[test]
    fn anthropic_upstream_headers_always_use_x_api_key() {
        let mut input = HeaderMap::new();
        input.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
        input.insert(
            "anthropic-beta",
            HeaderValue::from_static("interleaved-thinking-2025-05-14"),
        );
        let headers = build_upstream_headers_for(
            ProtocolPlan::native(ApiFormat::AnthropicMessages),
            &input,
            42,
            "sk-ant-secret",
        );
        assert_eq!(headers.get("x-api-key").unwrap(), "sk-ant-secret");
        assert!(headers.get(AUTHORIZATION).is_none());
        assert_eq!(headers.get("anthropic-version").unwrap(), "2023-06-01");
        assert_eq!(
            headers.get("anthropic-beta").unwrap(),
            "interleaved-thinking-2025-05-14"
        );

        let headers = build_upstream_headers_for(
            ProtocolPlan::native(ApiFormat::AnthropicMessages),
            &input,
            42,
            "relay-secret",
        );
        assert_eq!(headers.get("x-api-key").unwrap(), "relay-secret");
        assert!(headers.get(AUTHORIZATION).is_none());
        assert_eq!(headers.get("anthropic-version").unwrap(), "2023-06-01");
    }

    #[test]
    fn parse_chat_usage_should_split_cached_and_cache_creation_tokens() {
        let usage = parse_chat_usage(&json!({
            "prompt_tokens": 20,
        "completion_tokens": 7,
        "completion_tokens_details": {
            "reasoning_tokens": 2
        },
        "prompt_tokens_details": {
            "cached_tokens": 3,
            "cache_creation_tokens": 5
            }
        }))
        .expect("usage");

        assert_eq!(usage.input_tokens, 12);
        assert_eq!(usage.output_tokens, 7);
        assert_eq!(usage.cache_read_input_tokens, 3);
        assert_eq!(usage.cache_creation_input_tokens, 5);
        assert_eq!(usage.reasoning_output_tokens, 2);
    }

    #[test]
    fn parse_responses_usage_should_split_cached_and_cache_creation_tokens() {
        let usage = parse_responses_usage(&json!({
            "input_tokens": 18,
            "output_tokens": 4,
            "output_tokens_details": {
                "reasoning_tokens": 3
            },
            "input_tokens_details": {
                "cached_tokens": 2,
                "cache_creation_tokens": 6
            }
        }))
        .expect("usage");

        assert_eq!(usage.input_tokens, 10);
        assert_eq!(usage.output_tokens, 4);
        assert_eq!(usage.cache_read_input_tokens, 2);
        assert_eq!(usage.cache_creation_input_tokens, 6);
        assert_eq!(usage.reasoning_output_tokens, 3);
    }

    #[test]
    fn parse_chat_usage_should_record_reasoning_as_part_of_output_tokens() {
        let usage = parse_chat_usage(&json!({
            "prompt_tokens": 5,
            "completion_tokens": 11,
            "completion_tokens_details": {
                "reasoning_tokens": 7
            }
        }))
        .expect("usage");

        assert_eq!(usage.output_tokens, 11);
        assert_eq!(usage.reasoning_output_tokens, 7);
    }

    #[test]
    fn parse_responses_usage_should_record_reasoning_as_part_of_output_tokens() {
        let usage = parse_responses_usage(&json!({
            "input_tokens": 6,
            "output_tokens": 13,
            "output_tokens_details": {
                "reasoning_tokens": 8
            }
        }))
        .expect("usage");

        assert_eq!(usage.output_tokens, 13);
        assert_eq!(usage.reasoning_output_tokens, 8);
    }

    #[test]
    fn build_upstream_headers_should_preserve_allowed_api_headers() {
        let mut input = HeaderMap::new();
        input.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        input.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        input.insert("openai-beta", HeaderValue::from_static("responses=v1"));
        input.insert("openai-organization", HeaderValue::from_static("org_123"));
        input.insert("openai-project", HeaderValue::from_static("proj_123"));
        input.insert("idempotency-key", HeaderValue::from_static("request-123"));

        let headers = build_upstream_headers(&input, 37, "sk-upstream");

        assert_eq!(headers.get(CONTENT_TYPE), input.get(CONTENT_TYPE));
        assert_eq!(headers.get(ACCEPT), input.get(ACCEPT));
        assert_eq!(headers.get("openai-beta"), input.get("openai-beta"));
        assert_eq!(
            headers.get("openai-organization"),
            input.get("openai-organization")
        );
        assert_eq!(headers.get("openai-project"), input.get("openai-project"));
        assert_eq!(headers.get("idempotency-key"), input.get("idempotency-key"));
    }

    #[test]
    fn build_upstream_headers_should_preserve_codex_client_headers() {
        let mut input = HeaderMap::new();
        input.insert(
            "x-codex-beta-features",
            HeaderValue::from_static("remote_compaction_v2"),
        );
        input.insert(
            "x-codex-window-id",
            HeaderValue::from_static("019f1a41-81de-7591-8fff-a83093fb98b7:0"),
        );
        input.insert(
            "x-codex-turn-metadata",
            HeaderValue::from_static("{\"request_kind\":\"turn\"}"),
        );
        input.insert(
            "x-client-request-id",
            HeaderValue::from_static("019f1a41-81de-7591-8fff-a83093fb98b7"),
        );
        input.insert(
            "session-id",
            HeaderValue::from_static("019f1a41-81de-7591-8fff-a83093fb98b7"),
        );
        input.insert(
            "thread-id",
            HeaderValue::from_static("019f1a41-81de-7591-8fff-a83093fb98b7"),
        );
        input.insert("originator", HeaderValue::from_static("codex-tui"));
        let extra_headers = [
            ("x-codex-turn-state", "opaque-routing-token"),
            ("x-codex-parent-thread-id", "synthetic-parent"),
            ("version", "0.163.0"),
            ("x-openai-internal-codex-responses-lite", "true"),
            ("x-openai-subagent", "review"),
            ("x-openai-memgen-request", "true"),
            ("x-openai-internal-codex-residency", "us"),
            ("x-oai-attestation", "synthetic-attestation"),
            ("x-responsesapi-include-timing-metrics", "true"),
        ];
        for (name, value) in extra_headers {
            input.insert(name, HeaderValue::from_static(value));
        }
        input.append(
            "x-codex-beta-features",
            HeaderValue::from_static("another-feature"),
        );

        let headers = build_upstream_headers(&input, 37, "sk-upstream");

        for (name, value) in extra_headers {
            assert_eq!(headers[name], value, "{name}");
        }
        assert_eq!(
            headers
                .get_all("x-codex-beta-features")
                .iter()
                .collect::<Vec<_>>(),
            input
                .get_all("x-codex-beta-features")
                .iter()
                .collect::<Vec<_>>()
        );
        assert_eq!(
            headers.get("x-codex-beta-features"),
            input.get("x-codex-beta-features")
        );
        assert_eq!(
            headers.get("x-codex-window-id"),
            input.get("x-codex-window-id")
        );
        assert_eq!(
            headers.get("x-codex-turn-metadata"),
            input.get("x-codex-turn-metadata")
        );
        assert_eq!(
            headers.get("x-client-request-id"),
            input.get("x-client-request-id")
        );
        assert_eq!(headers.get("session-id"), input.get("session-id"));
        assert_eq!(headers.get("thread-id"), input.get("thread-id"));
        assert_eq!(headers.get("originator"), input.get("originator"));
    }

    #[test]
    fn build_upstream_headers_should_replace_auth_and_length_but_preserve_user_agent() {
        let mut input = HeaderMap::new();
        input.insert(AUTHORIZATION, HeaderValue::from_static("Bearer client-key"));
        input.insert(CONTENT_LENGTH, HeaderValue::from_static("999"));
        input.insert(USER_AGENT, HeaderValue::from_static("api-client/1.0"));

        let headers = build_upstream_headers(&input, 42, "sk-upstream");

        assert_eq!(
            headers.get(AUTHORIZATION),
            Some(&HeaderValue::from_static("Bearer sk-upstream"))
        );
        assert_eq!(
            headers.get(CONTENT_LENGTH),
            Some(&HeaderValue::from_static("42"))
        );
        assert_eq!(
            headers.get(USER_AGENT),
            Some(&HeaderValue::from_static("api-client/1.0"))
        );
    }

    #[test]
    fn build_upstream_headers_should_omit_user_agent_when_absent() {
        let input = HeaderMap::new();

        let headers = build_upstream_headers(&input, 42, "sk-upstream");

        assert!(headers.get(USER_AGENT).is_none());
    }

    #[test]
    fn build_upstream_headers_should_drop_proxy_and_cdn_headers() {
        let mut input = HeaderMap::new();
        for name in [
            "x-real-ip",
            "x-forwarded-for",
            "x-forwarded-proto",
            "forwarded",
            "via",
            "cf-ray",
            "cf-connecting-ip",
            "cdn-loop",
            "true-client-ip",
            "chatgpt-account-id",
            "x-openai-unrecognized-private-header",
        ] {
            input.insert(
                HeaderName::from_static(name),
                HeaderValue::from_static("ingress-value"),
            );
        }
        input.insert(COOKIE, HeaderValue::from_static("session=secret"));
        input.insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip, br"));

        let headers = build_upstream_headers(&input, 5, "sk-upstream");

        for name in [
            "x-real-ip",
            "x-forwarded-for",
            "x-forwarded-proto",
            "forwarded",
            "via",
            "cf-ray",
            "cf-connecting-ip",
            "cdn-loop",
            "true-client-ip",
            "cookie",
            "accept-encoding",
            "chatgpt-account-id",
            "x-openai-unrecognized-private-header",
        ] {
            assert!(
                !headers.contains_key(name),
                "header {name} should not be forwarded"
            );
        }
    }

    #[test]
    fn retry_429_should_have_quota_scope() {
        assert!(should_retry_response_status(429));
        assert_eq!(
            classify_failure_scope(Some(429), OutcomeOrigin::UpstreamResponse),
            FailureScope::Quota,
        );
    }

    #[test]
    fn provider_protocol_routing_should_require_model_opt_in_for_conversion() {
        let mut snapshot = UpstreamSnapshot::default();
        let mut compatible = test_provider(7, 100, 2);
        compatible.provider_type = "openai_compatible".to_string();

        assert_eq!(
            provider_protocol_plan(
                &snapshot,
                &compatible,
                ApiFormat::Responses,
                "model-a",
                true,
            ),
            None
        );
        snapshot.provider_models_by_provider.insert(
            compatible.id,
            std::collections::HashMap::from([(
                "model-a".to_string(),
                ProviderModelState {
                    enabled: true,
                    available: true,
                    responses_via_chat_enabled: true,
                    messages_via_chat_enabled: false,
                    messages_via_responses_enabled: false,
                },
            )]),
        );
        assert_eq!(
            provider_protocol_plan(
                &snapshot,
                &compatible,
                ApiFormat::Responses,
                "model-a",
                true,
            ),
            Some(ProtocolPlan::responses_via_chat())
        );
        assert_eq!(
            provider_protocol_plan(
                &snapshot,
                &compatible,
                ApiFormat::Responses,
                "model-a",
                false,
            ),
            None
        );

        let mut native_responses = test_provider(8, 100, 2);
        native_responses.provider_type = "openai_compatible_responses".to_string();
        assert_eq!(
            provider_protocol_plan(
                &snapshot,
                &native_responses,
                ApiFormat::Responses,
                "model-a",
                false,
            ),
            Some(ProtocolPlan::native(ApiFormat::Responses))
        );
        assert_eq!(
            provider_protocol_plan(
                &snapshot,
                &native_responses,
                ApiFormat::ChatCompletions,
                "model-a",
                true,
            ),
            None
        );

        let mut codex = test_provider(9, 100, 2);
        codex.provider_type = crate::codex_oauth::PROVIDER_TYPE.to_string();
        assert_eq!(
            provider_protocol_plan(&snapshot, &codex, ApiFormat::Responses, "model-a", false,),
            Some(ProtocolPlan::native(ApiFormat::Responses))
        );
        assert_eq!(
            provider_protocol_plan(
                &snapshot,
                &codex,
                ApiFormat::ChatCompletions,
                "model-a",
                true,
            ),
            None
        );
    }

    #[test]
    fn provider_inventory_should_exclude_a_model_missing_after_sync() {
        let mut snapshot = UpstreamSnapshot::default();
        let provider_with_model = test_provider(7, 100, 2);
        let provider_without_model = test_provider(8, 100, 2);
        snapshot.providers = vec![provider_with_model, provider_without_model];
        snapshot.provider_models_by_provider.insert(
            7,
            std::collections::HashMap::from([(
                "kimi-k3".to_string(),
                ProviderModelState {
                    enabled: true,
                    available: true,
                    responses_via_chat_enabled: false,
                    messages_via_chat_enabled: false,
                    messages_via_responses_enabled: false,
                },
            )]),
        );
        snapshot.provider_models_by_provider.insert(
            8,
            std::collections::HashMap::from([(
                "other-model".to_string(),
                ProviderModelState {
                    enabled: true,
                    available: true,
                    responses_via_chat_enabled: false,
                    messages_via_chat_enabled: false,
                    messages_via_responses_enabled: false,
                },
            )]),
        );

        let (routes, diagnostics) =
            collect_provider_routes(&snapshot, ApiFormat::ChatCompletions, "kimi-k3", true)
                .expect("route collection");

        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].provider.id, 7);
        assert!(diagnostics.rejections.iter().any(|rejection| {
            rejection.provider_id == Some(8) && rejection.code == "provider_model_not_registered"
        }));
    }

    #[test]
    fn provider_without_inventory_should_keep_legacy_wildcard_routing() {
        let snapshot = UpstreamSnapshot {
            providers: vec![test_provider(7, 100, 2)],
            ..UpstreamSnapshot::default()
        };

        let (routes, _) = collect_provider_routes(
            &snapshot,
            ApiFormat::ChatCompletions,
            "unlisted-model",
            true,
        )
        .expect("route collection");

        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].provider.id, 7);
    }

    #[test]
    fn chat_only_model_without_conversion_should_return_protocol_error() {
        let mut snapshot = UpstreamSnapshot::default();
        let mut provider = test_provider(7, 100, 2);
        provider.provider_type = "openai_compatible".to_string();
        snapshot.providers.push(provider);
        snapshot.provider_models_by_provider.insert(
            7,
            std::collections::HashMap::from([(
                "kimi-k3".to_string(),
                ProviderModelState {
                    enabled: true,
                    available: true,
                    responses_via_chat_enabled: false,
                    messages_via_chat_enabled: false,
                    messages_via_responses_enabled: false,
                },
            )]),
        );

        let error = collect_provider_routes(&snapshot, ApiFormat::Responses, "kimi-k3", true)
            .expect_err("protocol error");

        assert_eq!(error.status, StatusCode::BAD_REQUEST);
        assert_eq!(error.code, "model_protocol_unsupported");
        assert!(
            error
                .diagnostics
                .rejections
                .iter()
                .any(|rejection| rejection.code == "responses_via_chat_disabled")
        );
    }

    #[test]
    fn public_reason_counts_should_only_include_decisive_protocol_rejections() {
        let mut diagnostics = RouteDiagnostics::default();
        diagnostics.reject(
            Some(7),
            "kimi-k3",
            "model_inventory",
            "provider_model_not_registered",
            "missing from inventory",
        );
        diagnostics.reject(
            Some(8),
            "kimi-k3",
            "model_route",
            "model_route_excluded",
            "excluded by route",
        );
        diagnostics.reject(
            Some(9),
            "kimi-k3",
            "protocol",
            "responses_via_chat_disabled",
            "conversion disabled",
        );

        assert_eq!(
            diagnostics.public_reason_counts("model_protocol_unsupported"),
            vec![serde_json::json!({
                "code": "responses_via_chat_disabled",
                "count": 1,
            })],
        );
    }

    #[test]
    fn public_reason_counts_should_include_only_key_configuration_rejections() {
        let mut diagnostics = RouteDiagnostics::default();
        diagnostics.reject(
            Some(7),
            "kimi-k3",
            "static_configuration",
            "no_upstream_key_for_model",
            "no key",
        );
        diagnostics.reject(
            Some(8),
            "kimi-k3",
            "static_configuration",
            "no_enabled_upstream_key",
            "keys disabled",
        );
        diagnostics.reject(
            Some(9),
            "kimi-k3",
            "static_configuration",
            "no_enabled_upstream_endpoint",
            "no endpoint",
        );

        assert_eq!(
            diagnostics.public_reason_counts("no_upstream_key_for_model"),
            vec![
                serde_json::json!({ "code": "no_enabled_upstream_key", "count": 1 }),
                serde_json::json!({ "code": "no_upstream_key_for_model", "count": 1 }),
            ],
        );
    }

    #[test]
    fn public_reason_counts_should_fall_back_to_resolution_code() {
        let mut diagnostics = RouteDiagnostics::default();
        diagnostics.reject(
            Some(7),
            "kimi-k3",
            "model_inventory",
            "provider_model_not_registered",
            "missing from inventory",
        );

        assert_eq!(
            diagnostics.public_reason_counts("upstream_snapshot_failed"),
            vec![serde_json::json!({
                "code": "upstream_snapshot_failed",
                "count": 1,
            })],
        );
    }

    #[test]
    fn usage_capture_should_parse_complete_chat_body_inside_window() {
        let body = Bytes::from_static(
            br#"{"id":"chatcmpl","choices":[],"usage":{"prompt_tokens":20,"completion_tokens":7,"prompt_tokens_details":{"cached_tokens":3,"cache_creation_tokens":5}}}"#,
        );
        let mut capture = UsageCaptureBuffer::new(4096, 1024);

        capture.push(&body);
        let usage = extract_usage_from_capture("chat_completions", &capture).expect("usage");

        assert!(!capture.is_truncated());
        assert_eq!(usage.input_tokens, 12);
        assert_eq!(usage.output_tokens, 7);
        assert_eq!(usage.cache_read_input_tokens, 3);
        assert_eq!(usage.cache_creation_input_tokens, 5);
        assert_eq!(usage.reasoning_output_tokens, 0);
    }

    #[test]
    fn usage_capture_should_parse_tail_chat_usage_after_truncation() {
        let mut body = Vec::new();
        body.extend_from_slice(br#"{"id":"chatcmpl","choices":[{"message":{"content":""#);
        body.extend(std::iter::repeat_n(b'a', 4096));
        body.extend_from_slice(
            br#""}}],"usage":{"prompt_tokens":20,"completion_tokens":7,"prompt_tokens_details":{"cached_tokens":3,"cache_creation_tokens":5}}}"#,
        );
        let mut capture = UsageCaptureBuffer::new(256, 192);

        capture.push(&Bytes::from(body));
        let usage = extract_usage_from_capture("chat_completions", &capture).expect("usage");

        assert!(capture.is_truncated());
        assert!(capture.to_vec().len() <= 256);
        assert_eq!(usage.input_tokens, 12);
        assert_eq!(usage.output_tokens, 7);
        assert_eq!(usage.cache_read_input_tokens, 3);
        assert_eq!(usage.cache_creation_input_tokens, 5);
        assert_eq!(usage.reasoning_output_tokens, 0);
    }

    fn test_provider(id: i64, priority: i32, max_attempts: i32) -> UpstreamProvider {
        UpstreamProvider {
            request_timeout_ms: None,
            endpoint_failover: true,
            proxy_url: None,
            cost_multiplier: None,
            id,
            name: format!("provider-{id}"),
            provider_type: "openai".to_string(),
            enabled: true,
            priority,
            weight: 1,
            supports_include_usage: true,
            websocket_enabled: true,
            beta_features: Vec::new(),
            request_overrides: crate::request_overrides::RequestOverrides::default(),
            key_selection_strategy: "round_robin".to_string(),
            max_attempts,
            max_concurrency: None,
            circuit_breaker_enabled: true,
            circuit_breaker_failure_threshold: 3,
            circuit_breaker_open_ms: 30_000,
            circuit_breaker_half_open_success_threshold: 2,
        }
    }

    fn finish_attempt(
        status: i32,
    ) -> (
        crate::health::RuntimeHealthView,
        crate::health::RuntimeHealthView,
        crate::provider_runtime::ProviderRuntimeView,
    ) {
        let provider = test_provider(7, 100, 2);
        let provider_book = Arc::new(ProviderRuntimeBook::new());
        let endpoint_book = Arc::new(RuntimeHealthBook::new(1, 30_000));
        let key_book = Arc::new(RuntimeHealthBook::new(1, 30_000));
        let now_ms = 1_000;
        let reservation = UpstreamAttemptReservation {
            error_book: None,
            capacity: None,
            provider: Some(
                provider_book
                    .try_begin_attempt(&provider, now_ms)
                    .expect("provider attempt"),
            ),
            endpoint: Some(
                endpoint_book
                    .try_begin_attempt(70, now_ms)
                    .expect("endpoint attempt"),
            ),
            key: Some(key_book.try_begin_attempt(71, now_ms).expect("key attempt")),
        };
        let error = (status >= 400).then_some("upstream_status");
        reservation.finish(
            AttemptOutcome::upstream_response(status, error, error, Some(12)),
            &Metrics::new(),
        );
        (
            endpoint_book.snapshot(70, now_ms + 1),
            key_book.snapshot(71, now_ms + 1),
            provider_book.snapshot(&provider, now_ms + 1),
        )
    }

    #[test]
    fn key_failure_should_record_endpoint_and_key_once_without_provider_outcome() {
        let (endpoint, key, provider) = finish_attempt(401);

        assert_eq!((endpoint.success_count, endpoint.failure_count), (1, 0));
        assert_eq!((key.success_count, key.failure_count), (0, 1));
        assert_eq!((provider.success_count, provider.failure_count), (0, 0));
    }

    #[test]
    fn provider_failure_should_record_endpoint_and_provider_once() {
        let (endpoint, key, provider) = finish_attempt(503);

        assert_eq!((endpoint.success_count, endpoint.failure_count), (0, 1));
        assert_eq!((key.success_count, key.failure_count), (0, 0));
        assert_eq!((provider.success_count, provider.failure_count), (0, 1));
    }

    #[test]
    fn model_and_quota_failures_should_not_count_as_provider_outcomes() {
        for status in [404, 429] {
            let (_, _, provider) = finish_attempt(status);
            assert_eq!(
                (provider.success_count, provider.failure_count),
                (0, 0),
                "provider outcome changed for status {status}",
            );
        }
    }

    fn schedulable_provider(id: i64, priority: i32) -> SchedulableProvider {
        let provider = test_provider(id, priority, 2);
        SchedulableProvider {
            route: ProviderRoute {
                provider,
                upstream_model: "model-a".to_string(),
                route_priority: priority,
                route_weight: 1,
                protocol: ProtocolPlan::native(ApiFormat::ChatCompletions),
            },
            effective_priority: priority,
            effective_weight: 1,
            keys: vec![
                UpstreamKey {
                    id: id * 10,
                    provider_id: id,
                    name: "key-a".to_string(),
                    secret: "secret".to_string(),
                    enabled: true,
                    priority: 100,
                    weight: 1,
                },
                UpstreamKey {
                    id: id * 10 + 1,
                    provider_id: id,
                    name: "key-b".to_string(),
                    secret: "secret".to_string(),
                    enabled: true,
                    priority: 100,
                    weight: 1,
                },
            ],
            endpoints: vec![crate::types::UpstreamEndpoint {
                id: id * 100,
                provider_id: id,
                name: "endpoint".to_string(),
                base_url: "https://example.com".to_string(),
                enabled: true,
                priority: 100,
                weight: 1,
            }],
            price: None,
        }
    }

    #[test]
    fn affinity_provider_should_remain_first_after_higher_priority_provider_is_added() {
        let attempts = build_scheduled_attempts(
            vec![schedulable_provider(1, 10), schedulable_provider(2, 0)],
            Some(1),
            ProxyOperation::Generate,
        );

        assert_eq!(attempts.first().map(|attempt| attempt.provider.id), Some(1));
    }

    #[test]
    fn candidate_plan_should_limit_providers_and_preserve_per_provider_settings() {
        let providers = (1..=6)
            .map(|id| schedulable_provider(id, 100))
            .collect::<Vec<_>>();
        let attempts = build_scheduled_attempts(providers, None, ProxyOperation::Generate);
        let provider_ids = attempts
            .iter()
            .map(|attempt| attempt.provider.id)
            .collect::<HashSet<_>>();

        assert_eq!(provider_ids.len(), 3);
        assert_eq!(attempts.len(), 6);
        for provider_id in provider_ids {
            assert_eq!(
                attempts
                    .iter()
                    .filter(|attempt| attempt.provider.id == provider_id)
                    .count(),
                2
            );
        }
    }

    #[test]
    fn ordered_model_route_ignores_legacy_provider_weight_and_priority() {
        let mut a = schedulable_provider(2, 10);
        let mut b = schedulable_provider(1, 10);
        a.effective_weight = 0;
        b.effective_weight = 0;
        a.route.provider.priority = 0;
        a.route.provider.weight = i32::MAX;
        b.route.provider.priority = 1000;
        b.route.provider.weight = 1;
        let ordered = super::order_schedulable_providers(vec![a, b], None);
        assert_eq!(
            ordered
                .iter()
                .map(|p| p.route.provider.id)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
    }

    #[test]
    fn sse_sniff_distinguishes_split_fields_from_json_and_other_bodies() {
        for prefix in [b"".as_slice(), b"\r\n", b"d", b"data", b"eve", b"retry"] {
            assert_eq!(super::sse_prefix(prefix), None, "{prefix:?}");
        }
        for prefix in [
            b"data:".as_slice(),
            b"event:",
            b"id:",
            b"retry:",
            b"\r\n: ping",
        ] {
            assert_eq!(super::sse_prefix(prefix), Some(true), "{prefix:?}");
        }
        for prefix in [
            b"{\"output\":[]}".as_slice(),
            b" [1]",
            b"null",
            b"<html>",
            b"database",
            b" data:",
        ] {
            assert_eq!(super::sse_prefix(prefix), Some(false), "{prefix:?}");
        }
    }

    #[test]
    fn sse_preflight_parser_should_ignore_keepalive_and_accept_first_json_event() {
        let mut parser = SseParser::new("responses");
        let keepalive = parser.push_bytes(&Bytes::from_static(b": keepalive\n\n"));
        assert!(!keepalive.saw_valid_event);
        assert!(!keepalive.saw_error_event);

        let event = parser.push_bytes(&Bytes::from_static(
            b"event: response.created\ndata: {\"type\":\"response.created\"}\n\n",
        ));
        assert!(event.saw_valid_event);
        assert!(!event.saw_error_event);
    }

    #[test]
    fn sse_preflight_parser_should_reject_error_event() {
        let mut parser = SseParser::new("responses");
        let event = parser.push_bytes(&Bytes::from_static(
            b"event: response.failed\ndata: {\"type\":\"response.failed\"}\n\n",
        ));

        assert!(event.saw_error_event);
        assert!(!event.saw_valid_event);
    }

    #[test]
    fn failure_scope_should_follow_gateway_classification_table() {
        for (status, expected) in [
            (200, FailureScope::Success),
            (302, FailureScope::Success),
            (401, FailureScope::Key),
            (403, FailureScope::Key),
            (402, FailureScope::Quota),
            (429, FailureScope::Quota),
            (404, FailureScope::Model),
            (408, FailureScope::Provider),
            (409, FailureScope::Provider),
            (425, FailureScope::Provider),
            (503, FailureScope::Provider),
            (422, FailureScope::Client),
        ] {
            assert_eq!(
                classify_failure_scope(Some(status), OutcomeOrigin::UpstreamResponse),
                expected,
                "unexpected scope for status {status}",
            );
        }
        assert_eq!(
            classify_failure_scope(Some(400), OutcomeOrigin::LocalTransport),
            FailureScope::Provider,
        );
    }

    #[test]
    fn upstream_model_error_body_should_override_retryable_5xx_scope() {
        let mut capture = UsageCaptureBuffer::new(4096, 1024);
        capture.push(&Bytes::from_static(
            br#"{"error":{"message":"model unavailable","type":"model_not_found"}}"#,
        ));

        assert_eq!(
            classify_failure_scope_with_body(
                Some(StatusCode::BAD_GATEWAY.as_u16() as i32),
                OutcomeOrigin::UpstreamResponse,
                &capture,
            ),
            FailureScope::Model,
        );
    }

    #[test]
    fn ordinary_5xx_body_should_remain_provider_scoped() {
        let mut capture = UsageCaptureBuffer::new(4096, 1024);
        capture.push(&Bytes::from_static(
            br#"{"error":{"message":"temporary outage","type":"server_error"}}"#,
        ));

        assert_eq!(
            classify_failure_scope_with_body(
                Some(StatusCode::BAD_GATEWAY.as_u16() as i32),
                OutcomeOrigin::UpstreamResponse,
                &capture,
            ),
            FailureScope::Provider,
        );
    }

    #[test]
    fn explicit_rule_is_self_contained_and_not_filtered_by_default_route() {
        use crate::db::upstream_config::{RoutePolicy, RouteTarget};

        let mut snap = UpstreamSnapshot::default();
        snap.providers.push(test_provider(1, 100, 1));
        snap.providers.push(test_provider(2, 100, 1));
        snap.provider_models_by_provider.insert(
            2,
            std::collections::HashMap::from([(
                "deepseek-v4".to_string(),
                crate::cache::upstream_cache::ProviderModelState {
                    enabled: true,
                    available: true,
                    responses_via_chat_enabled: false,
                    messages_via_chat_enabled: false,
                    messages_via_responses_enabled: false,
                },
            )]),
        );
        // Default route only includes provider 1, NOT provider 2.
        snap.route_policies.insert(
            "*".to_string(),
            RoutePolicy {
                model_name: "*".to_string(),
                enabled: true,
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
            },
        );
        // Explicit rule maps alias to provider 2's real model.
        snap.route_policies.insert(
            "deepseek-v4[1m]".to_string(),
            RoutePolicy {
                model_name: "deepseek-v4[1m]".to_string(),
                enabled: true,
                mode: "weighted".to_string(),
                sticky: false,
                failover: false,
                model_fallback: false,
                targets: vec![RouteTarget {
                    provider_id: 2,
                    upstream_model: Some("deepseek-v4".to_string()),
                    enabled: true,
                    priority: 20,
                    weight: 3,
                }],
            },
        );

        let (routes, _) =
            collect_provider_routes(&snap, ApiFormat::ChatCompletions, "deepseek-v4[1m]", false)
                .expect("explicit alias rule must not be excluded by default route");
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].provider.id, 2);
        assert_eq!(routes[0].upstream_model, "deepseek-v4");
        assert_eq!(routes[0].route_priority, 20);
        assert_eq!(routes[0].route_weight, 3);
    }

    #[test]
    fn disabled_same_name_rule_falls_back_to_default_while_disabled_mapping_blocks() {
        use crate::db::upstream_config::{RoutePolicy, RouteTarget};

        let mut snap = UpstreamSnapshot::default();
        snap.providers.push(test_provider(1, 100, 1));
        snap.providers.push(test_provider(2, 100, 1));
        snap.provider_models_by_provider.insert(
            1,
            std::collections::HashMap::from([(
                "gpt-5".to_string(),
                crate::cache::upstream_cache::ProviderModelState {
                    enabled: true,
                    available: true,
                    responses_via_chat_enabled: false,
                    messages_via_chat_enabled: false,
                    messages_via_responses_enabled: false,
                },
            )]),
        );
        snap.route_policies.insert(
            "*".to_string(),
            RoutePolicy {
                model_name: "*".to_string(),
                enabled: true,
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
            },
        );
        // Same-name custom rule disabled -> should fall back to default route (provider 1).
        snap.route_policies.insert(
            "gpt-5".to_string(),
            RoutePolicy {
                model_name: "gpt-5".to_string(),
                enabled: false,
                mode: "ordered".to_string(),
                sticky: true,
                failover: true,
                model_fallback: false,
                targets: vec![RouteTarget {
                    provider_id: 2,
                    upstream_model: None,
                    enabled: true,
                    priority: 10,
                    weight: 1,
                }],
            },
        );
        // Renamed alias rule disabled -> must block with 403 even if provider 2 is unsynced.
        snap.route_policies.insert(
            "gpt-5-alias".to_string(),
            RoutePolicy {
                model_name: "gpt-5-alias".to_string(),
                enabled: false,
                mode: "ordered".to_string(),
                sticky: true,
                failover: true,
                model_fallback: false,
                targets: vec![RouteTarget {
                    provider_id: 1,
                    upstream_model: Some("gpt-5".to_string()),
                    enabled: true,
                    priority: 10,
                    weight: 1,
                }],
            },
        );

        let (routes, _) =
            collect_provider_routes(&snap, ApiFormat::ChatCompletions, "gpt-5", false)
                .expect("disabled same-name rule should fall back to default route");
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].provider.id, 1);

        let Err(err) =
            collect_provider_routes(&snap, ApiFormat::ChatCompletions, "gpt-5-alias", false)
        else {
            panic!("disabled mapping alias must be rejected");
        };
        assert_eq!(err.status, StatusCode::FORBIDDEN);
        assert_eq!(err.code, "model_disabled");
    }

    #[test]
    fn gemini_upstream_path_rewrites_model_and_strips_client_key() {
        let original = "/v1beta/models/my-alias:streamGenerateContent?key=lg_client&alt=sse"
            .parse::<hyper::http::uri::PathAndQuery>()
            .expect("path");
        let generate = upstream_path_and_query_for_model(
            Some(&original),
            ProtocolPlan::native(ApiFormat::Gemini),
            ProxyOperation::Generate,
            "gemini-2.5-pro",
            true,
        )
        .expect("gemini stream path");
        assert_eq!(
            generate,
            "/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        );

        let count = upstream_path_and_query_for_model(
            Some(&original),
            ProtocolPlan::native(ApiFormat::Gemini),
            ProxyOperation::CountTokens,
            "gemini-2.5-pro",
            false,
        )
        .expect("gemini countTokens path");
        assert_eq!(count, "/models/gemini-2.5-pro:countTokens?alt=sse");
    }

    #[test]
    fn gemini_protocol_plan_matches_only_native_gemini_provider() {
        let snap = UpstreamSnapshot::default();
        let mut gemini = test_provider(1, 100, 1);
        gemini.provider_type = "gemini".to_string();
        let mut openai = test_provider(2, 100, 1);
        openai.provider_type = "openai_compatible".to_string();

        assert_eq!(
            provider_protocol_plan(&snap, &gemini, ApiFormat::Gemini, "gemini-2.5-pro", true),
            Some(ProtocolPlan::native(ApiFormat::Gemini))
        );
        assert_eq!(
            provider_protocol_plan(
                &snap,
                &gemini,
                ApiFormat::ChatCompletions,
                "gemini-2.5-pro",
                true
            ),
            None
        );
        assert_eq!(
            provider_protocol_plan(&snap, &openai, ApiFormat::Gemini, "gemini-2.5-pro", true),
            None
        );
    }

    #[test]
    fn gemini_sse_parser_observes_first_token_and_usage_metadata() {
        let mut parser = SseParser::new("gemini");
        let chunk1 = Bytes::from_static(
            b"data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Hello\"}]}}]}\r\n\r\n",
        );
        let out1 = parser.push_bytes(&chunk1);
        assert!(out1.saw_valid_event);
        assert!(out1.saw_first_token);
        assert!(out1.usage.is_none());

        let chunk2 = Bytes::from_static(
            b"data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\" world\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":120,\"cachedContentTokenCount\":20,\"candidatesTokenCount\":15,\"thoughtsTokenCount\":10,\"totalTokenCount\":145}}\r\n\r\n",
        );
        let out2 = parser.push_bytes(&chunk2);
        assert!(out2.saw_valid_event);
        assert!(!out2.saw_first_token);
        let usage = out2.usage.expect("gemini sse usage");
        assert_eq!(usage.input_tokens, 100);
        assert_eq!(usage.cache_read_input_tokens, 20);
        assert_eq!(usage.output_tokens, 25);
        assert_eq!(usage.reasoning_output_tokens, 10);
    }

    #[test]
    fn gemini_truncated_capture_window_extracts_usage_metadata() {
        let mut capture = UsageCaptureBuffer::new(256, 192);
        capture.push(&Bytes::from(vec![b'x'; 512]));
        capture.push(&Bytes::from_static(
            br#","usageMetadata":{"promptTokenCount":80,"cachedContentTokenCount":30,"candidatesTokenCount":12,"thoughtsTokenCount":8}}"#,
        ));
        assert!(capture.is_truncated());
        let usage = extract_usage_from_capture("gemini", &capture).expect("gemini tail usage");
        assert_eq!(usage.input_tokens, 50);
        assert_eq!(usage.cache_read_input_tokens, 30);
        assert_eq!(usage.output_tokens, 20);
        assert_eq!(usage.reasoning_output_tokens, 8);
    }

    #[test]
    fn gemini_not_found_model_error_is_model_scoped() {
        assert!(upstream_error_is_model_scoped(
            br#"{"error":{"code":404,"message":"models/gemini-unknown is not found for API version v1beta","status":"NOT_FOUND"}}"#
        ));
        assert!(!upstream_error_is_model_scoped(
            br#"{"error":{"code":404,"message":"resource not found","status":"NOT_FOUND"}}"#
        ));
    }

    fn test_runtime_snapshot() -> crate::runtime_settings::RuntimeSettingsSnapshot {
        crate::runtime_settings::RuntimeSettingsSnapshot {
            price_sync: crate::price_sync::SyncConfig::from_env(),
            codex_client_version: crate::codex_version::CodexClientVersionConfig::from_env(),
            inject_include_usage: true,
            encrypted_content_recovery: false,
            endpoint_selector_strategy: crate::selector::EndpointSelectorStrategy::Weighted,
            usage_capture_bytes: 16 * 1024,
            usage_capture_tail_bytes: 4 * 1024,
            request_log_retention_days: 30,
            stats_daily_retention_days: 90,
            outbound_proxy_url: None,
        }
    }

    #[test]
    fn round_robin_keys_rotate_even_within_sticky_session() {
        let mut scheduled = schedulable_provider(1, 10);
        scheduled.route.provider.key_selection_strategy = "round_robin".to_string();
        // Simulate rotated key order [key 11, key 10] from KeyRotationBook.
        scheduled.keys.reverse();
        let attempts = build_scheduled_attempts(vec![scheduled], Some(1), ProxyOperation::Generate);
        let mut plan = super::UpstreamPlan {
            sticky: true,
            model_fallback: false,
            route_policy: None,
            runtime: test_runtime_snapshot(),
            attempts,
            transient_spill_provider_ids: HashSet::new(),
            diagnostics: RouteDiagnostics::default(),
        };
        let binding = crate::affinity::AffinityBinding {
            provider_id: 1,
            upstream_key_id: Some(10),
            endpoint_id: Some(100),
            generation: 1,
            confirmed: true,
        };
        assert!(plan.prefer_target(binding));
        assert_eq!(plan.attempts[0].key.id, 11);
        assert_eq!(plan.attempts[1].key.id, 10);
    }

    #[test]
    fn sticky_round_robin_keys_preserve_bound_key_within_session() {
        let mut scheduled = schedulable_provider(1, 10);
        scheduled.route.provider.key_selection_strategy = "sticky_round_robin".to_string();
        scheduled.keys.reverse(); // [11, 10]
        let attempts = build_scheduled_attempts(vec![scheduled], Some(1), ProxyOperation::Generate);
        let mut plan = super::UpstreamPlan {
            sticky: true,
            model_fallback: false,
            route_policy: None,
            runtime: test_runtime_snapshot(),
            attempts,
            transient_spill_provider_ids: HashSet::new(),
            diagnostics: RouteDiagnostics::default(),
        };
        let binding = crate::affinity::AffinityBinding {
            provider_id: 1,
            upstream_key_id: Some(10),
            endpoint_id: Some(100),
            generation: 1,
            confirmed: true,
        };
        assert!(plan.prefer_target(binding));
        assert_eq!(plan.attempts[0].key.id, 10);
        assert_eq!(plan.attempts[1].key.id, 11);
    }

    #[test]
    fn route_round_robin_rotates_providers_deterministically() {
        let rotation = crate::key_rotation::KeyRotationBook::new();
        let make_providers = || {
            vec![
                schedulable_provider(3, 100),
                schedulable_provider(1, 100),
                schedulable_provider(2, 100),
            ]
        };
        let first: Vec<i64> = super::order_schedulable_providers_with_rotation(
            make_providers(),
            None,
            Some((&rotation, "*")),
        )
        .into_iter()
        .map(|p| p.route.provider.id)
        .collect();
        let second: Vec<i64> = super::order_schedulable_providers_with_rotation(
            make_providers(),
            None,
            Some((&rotation, "*")),
        )
        .into_iter()
        .map(|p| p.route.provider.id)
        .collect();
        let pinned: Vec<i64> = super::order_schedulable_providers_with_rotation(
            make_providers(),
            Some(2),
            Some((&rotation, "*")),
        )
        .into_iter()
        .map(|p| p.route.provider.id)
        .collect();
        let third: Vec<i64> = super::order_schedulable_providers_with_rotation(
            make_providers(),
            None,
            Some((&rotation, "*")),
        )
        .into_iter()
        .map(|p| p.route.provider.id)
        .collect();

        assert_eq!(first, vec![1, 2, 3]);
        assert_eq!(second, vec![2, 3, 1]);
        // Sticky session pinning must not advance the round-robin cursor for new sessions.
        assert_eq!(pinned[0], 2);
        assert_eq!(third, vec![3, 1, 2]);
    }

    #[test]
    fn same_provider_multi_model_fallback_is_off_by_default_and_activates_when_enabled() {
        use crate::db::upstream_config::{RoutePolicy, RouteTarget};

        let mut snap = UpstreamSnapshot::default();
        snap.providers.push(test_provider(1, 100, 1));
        snap.provider_models_by_provider.insert(
            1,
            std::collections::HashMap::from([
                (
                    "gpt-5.4".to_string(),
                    crate::cache::upstream_cache::ProviderModelState {
                        enabled: true,
                        available: true,
                        responses_via_chat_enabled: false,
                        messages_via_chat_enabled: false,
                        messages_via_responses_enabled: false,
                    },
                ),
                (
                    "gpt-5.3".to_string(),
                    crate::cache::upstream_cache::ProviderModelState {
                        enabled: true,
                        available: true,
                        responses_via_chat_enabled: false,
                        messages_via_chat_enabled: false,
                        messages_via_responses_enabled: false,
                    },
                ),
            ]),
        );

        let base_targets = vec![
            RouteTarget {
                provider_id: 1,
                upstream_model: Some("gpt-5.4".to_string()),
                enabled: true,
                priority: 10,
                weight: 1,
            },
            RouteTarget {
                provider_id: 1,
                upstream_model: Some("gpt-5.3".to_string()),
                enabled: true,
                priority: 20,
                weight: 1,
            },
        ];

        // 1. Default model_fallback: false -> only primary model (gpt-5.4) is scheduled;
        //    gpt-5.3 is rejected with model_fallback_disabled.
        snap.route_policies.insert(
            "gpt-main".to_string(),
            RoutePolicy {
                model_name: "gpt-main".to_string(),
                enabled: true,
                mode: "ordered".to_string(),
                sticky: true,
                failover: true,
                model_fallback: false,
                targets: base_targets.clone(),
            },
        );
        let (routes_off, diag_off) =
            collect_provider_routes(&snap, ApiFormat::ChatCompletions, "gpt-main", false)
                .expect("primary model route should resolve");
        assert_eq!(routes_off.len(), 1);
        assert_eq!(routes_off[0].provider.id, 1);
        assert_eq!(routes_off[0].upstream_model, "gpt-5.4");
        assert!(
            diag_off
                .rejections
                .iter()
                .any(|r| r.upstream_model == "gpt-5.3" && r.code == "model_fallback_disabled"),
            "expected standby model rejection when model_fallback is false"
        );

        // Even if gpt-5.4 is unavailable in inventory, model_fallback: false must NOT auto-downgrade to gpt-5.3.
        snap.provider_models_by_provider
            .get_mut(&1)
            .unwrap()
            .get_mut("gpt-5.4")
            .unwrap()
            .available = false;
        let err = collect_provider_routes(&snap, ApiFormat::ChatCompletions, "gpt-main", false)
            .expect_err("must not auto-downgrade to gpt-5.3 when model_fallback is false");
        assert!(
            err.diagnostics
                .rejections
                .iter()
                .any(|r| r.upstream_model == "gpt-5.3" && r.code == "model_fallback_disabled")
        );

        // 2. Enabling model_fallback: true -> both same-provider models resolve in priority order,
        //    and when gpt-5.4 is unavailable it falls through cleanly to gpt-5.3.
        snap.route_policies
            .get_mut("gpt-main")
            .unwrap()
            .model_fallback = true;
        let (routes_fallback_only, _) =
            collect_provider_routes(&snap, ApiFormat::ChatCompletions, "gpt-main", false)
                .expect("fallback model should activate when primary is unavailable");
        assert_eq!(routes_fallback_only.len(), 1);
        assert_eq!(routes_fallback_only[0].upstream_model, "gpt-5.3");

        snap.provider_models_by_provider
            .get_mut(&1)
            .unwrap()
            .get_mut("gpt-5.4")
            .unwrap()
            .available = true;
        let (routes_on, _) =
            collect_provider_routes(&snap, ApiFormat::ChatCompletions, "gpt-main", false)
                .expect("both same-provider targets should resolve when model_fallback is true");
        assert_eq!(routes_on.len(), 2);
        assert_eq!(routes_on[0].provider.id, 1);
        assert_eq!(routes_on[0].upstream_model, "gpt-5.4");
        assert_eq!(routes_on[1].provider.id, 1);
        assert_eq!(routes_on[1].upstream_model, "gpt-5.3");
    }

    #[test]
    fn wildcard_rule_routes_matching_models_and_yields_to_exact_rule() {
        use crate::db::upstream_config::{RoutePolicy, RouteTarget};

        let mut snap = UpstreamSnapshot::default();
        snap.providers.push(test_provider(1, 100, 1));
        snap.providers.push(test_provider(2, 100, 1));
        snap.route_policies.insert(
            "gpt-5*".to_string(),
            RoutePolicy {
                model_name: "gpt-5*".to_string(),
                enabled: true,
                mode: "ordered".to_string(),
                sticky: true,
                failover: true,
                model_fallback: false,
                targets: vec![RouteTarget {
                    provider_id: 2,
                    upstream_model: None,
                    enabled: true,
                    priority: 10,
                    weight: 1,
                }],
            },
        );
        snap.route_policies.insert(
            "gpt-5.4".to_string(),
            RoutePolicy {
                model_name: "gpt-5.4".to_string(),
                enabled: true,
                mode: "ordered".to_string(),
                sticky: true,
                failover: true,
                model_fallback: false,
                targets: vec![RouteTarget {
                    provider_id: 1,
                    upstream_model: Some("gpt-5.4-exact".to_string()),
                    enabled: true,
                    priority: 10,
                    weight: 1,
                }],
            },
        );

        let (wildcard_routes, _) =
            collect_provider_routes(&snap, ApiFormat::ChatCompletions, "gpt-5-mini", false)
                .expect("wildcard rule should match gpt-5-mini");
        assert_eq!(wildcard_routes.len(), 1);
        assert_eq!(wildcard_routes[0].provider.id, 2);
        assert_eq!(wildcard_routes[0].upstream_model, "gpt-5-mini");

        let (exact_routes, _) =
            collect_provider_routes(&snap, ApiFormat::ChatCompletions, "gpt-5.4", false)
                .expect("exact rule should override wildcard");
        assert_eq!(exact_routes.len(), 1);
        assert_eq!(exact_routes[0].provider.id, 1);
        assert_eq!(exact_routes[0].upstream_model, "gpt-5.4-exact");
    }

    #[test]
    fn attempt_exclusions_and_budget_isolate_same_provider_model_fallback() {
        let mut p1_54 = schedulable_provider(1, 10);
        p1_54.route.upstream_model = "gpt-5.4".to_string();
        p1_54.route.provider.max_attempts = 1;
        let mut p1_53 = schedulable_provider(1, 20);
        p1_53.route.upstream_model = "gpt-5.3".to_string();
        p1_53.route.provider.max_attempts = 1;

        let attempts = build_scheduled_attempts(vec![p1_54, p1_53], None, ProxyOperation::Generate);
        let a54 = attempts
            .iter()
            .find(|a| a.upstream_model == "gpt-5.4")
            .unwrap();
        let a53 = attempts
            .iter()
            .find(|a| a.upstream_model == "gpt-5.3" && a.key.id == a54.key.id)
            .unwrap();

        let mut exclusions = super::AttemptExclusions::default();
        exclusions.note_attempt(a54);
        exclusions.avoid_provider_model(a54.provider.id, &a54.upstream_model);
        exclusions.avoid_key_model(a54.key.id, &a54.upstream_model);
        exclusions.avoid_endpoint_model(a54.endpoint.id, &a54.upstream_model);
        assert!(exclusions.should_skip(a54));
        assert!(
            !exclusions.should_skip(a53),
            "model-scoped exclusions on gpt-5.4 must not block gpt-5.3 on the same provider/key/endpoint"
        );

        let mut budget = crate::resilience::AttemptBudget::new(std::time::Duration::from_secs(30));
        budget.note_send_for_target(1, "gpt-5.4");
        assert!(!budget.target_available(1, "gpt-5.4", 1, true));
        assert!(
            budget.target_available(1, "gpt-5.3", 1, true),
            "fallback model gets its own attempt allowance when model_fallback is enabled"
        );
        assert!(
            !budget.target_available(1, "gpt-5.3", 1, false),
            "when model_fallback is disabled, provider attempt cap remains shared"
        );
    }

    #[test]
    fn anthropic_models_client_detects_claude_cli_even_with_dual_auth_headers() {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer cg_test"));
        headers.insert("x-api-key", HeaderValue::from_static("cg_test"));
        headers.insert(USER_AGENT, HeaderValue::from_static("claude-cli/2.1.334"));
        assert!(super::is_anthropic_models_client(&headers));

        let mut openai_headers = HeaderMap::new();
        openai_headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer cg_test"));
        openai_headers.insert(USER_AGENT, HeaderValue::from_static("openai-python/1.0"));
        assert!(!super::is_anthropic_models_client(&openai_headers));
    }

    #[test]
    fn wrapped_502_rate_limit_and_400_model_capability_classify_without_provider_penalty() {
        let mut quota_capture = UsageCaptureBuffer::new(4096, 1024);
        quota_capture.push(&Bytes::from_static(
            br#"{"error":{"type":"api_error","message":"Upstream HTTP 429: {\"error\":{\"message\":\"Resource exhausted\"}}"}}"#,
        ));
        assert_eq!(
            classify_failure_scope_with_body(
                Some(StatusCode::BAD_GATEWAY.as_u16() as i32),
                OutcomeOrigin::UpstreamResponse,
                &quota_capture,
            ),
            FailureScope::Quota,
        );

        let mut model_capture = UsageCaptureBuffer::new(4096, 1024);
        model_capture.push(&Bytes::from_static(
            br#"{"error":{"type":"invalid_request_error","message":"The 'gpt-6.3-astra' model is not supported when using Codex with a ChatGPT account."}}"#,
        ));
        assert_eq!(
            classify_failure_scope_with_body(
                Some(StatusCode::BAD_REQUEST.as_u16() as i32),
                OutcomeOrigin::UpstreamResponse,
                &model_capture,
            ),
            FailureScope::Model,
        );

        let mut client_capture = UsageCaptureBuffer::new(4096, 1024);
        client_capture.push(&Bytes::from_static(
            br#"{"error":{"type":"invalid_request_error","code":"context_length_exceeded","message":"Your input exceeds the context window."}}"#,
        ));
        assert_eq!(
            classify_failure_scope_with_body(
                Some(StatusCode::BAD_REQUEST.as_u16() as i32),
                OutcomeOrigin::UpstreamResponse,
                &client_capture,
            ),
            FailureScope::Client,
        );

        assert!(super::error_rejects_injected_include_usage(
            br#"{"error":{"message":"Extra inputs are not permitted: stream_options.include_usage","code":"extra_forbidden"}}"#
        ));
        assert!(!super::error_rejects_injected_include_usage(
            br#"{"error":{"message":"Your input exceeds the context window"}}"#
        ));
    }

    #[test]
    fn sole_avoided_affinity_provider_is_promoted_as_last_resort_while_multi_provider_avoids_it() {
        let trace_for = |id: i64| super::RouteCandidateTrace {
            provider_id: id,
            upstream_model: "gpt-6.3-astra".to_string(),
            priority: 100,
            weight: 1,
            attempt_budget: 2,
            upstream_api_format: "responses",
            conversion_mode: None,
        };

        // 1. Sole healthy provider is affinity-avoided -> promoted instead of self-sabotaging to 503.
        let mut sole_schedulable = Vec::new();
        let mut sole_diag = super::RouteDiagnostics::default();
        super::finalize_avoided_schedulable_providers(
            &mut sole_schedulable,
            vec![(schedulable_provider(2, 100), trace_for(2))],
            &mut sole_diag,
        );
        assert_eq!(sole_schedulable.len(), 1);
        assert_eq!(sole_schedulable[0].route.provider.id, 2);
        assert!(sole_diag.rejections.is_empty());
        assert_eq!(sole_diag.candidates.len(), 1);

        // 2. Healthy backup provider exists -> avoided provider stays avoided so traffic fails over.
        let mut multi_schedulable = vec![schedulable_provider(9, 100)];
        let mut multi_diag = super::RouteDiagnostics::default();
        super::finalize_avoided_schedulable_providers(
            &mut multi_schedulable,
            vec![(schedulable_provider(2, 100), trace_for(2))],
            &mut multi_diag,
        );
        assert_eq!(multi_schedulable.len(), 1);
        assert_eq!(multi_schedulable[0].route.provider.id, 9);
        assert_eq!(multi_diag.rejections.len(), 1);
        assert_eq!(multi_diag.rejections[0].code, "affinity_provider_avoided");
    }
}
