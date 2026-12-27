use hyper::header::{AUTHORIZATION, HeaderName, HeaderValue};
use hyper::{HeaderMap, Method, Request, StatusCode, Uri};
use serde_json::{Map, Value};

use crate::types::Usage;

pub const PROVIDER_TYPE: &str = "gemini";
pub const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
pub const DEFAULT_BASE_PATH: &str = "/v1beta";
pub const X_GOOG_API_KEY: HeaderName = HeaderName::from_static("x-goog-api-key");
const X_API_KEY: HeaderName = HeaderName::from_static("x-api-key");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeminiAction {
    GenerateContent,
    StreamGenerateContent,
    CountTokens,
}

impl GeminiAction {
    pub fn suffix(self) -> &'static str {
        match self {
            Self::GenerateContent => "generateContent",
            Self::StreamGenerateContent => "streamGenerateContent",
            Self::CountTokens => "countTokens",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GeminiRoute {
    ListModels,
    GetModel { model: String },
    GenerateContent { model: String, stream: bool },
    CountTokens { model: String },
}

/// Parse native Google Gemini API paths under `/v1beta/...` and `/v1/...`.
///
/// `GET /v1/models` is intentionally left to `proxy::list_models`, which handles
/// OpenAI, Anthropic, and Gemini model listing based on client headers/query.
pub fn parse_route(method: &Method, path: &str) -> Option<GeminiRoute> {
    let (is_v1beta, rest) = if let Some(rest) = path.strip_prefix("/v1beta") {
        (true, rest)
    } else {
        let rest = path.strip_prefix("/v1")?;
        (false, rest)
    };

    if *method == Method::GET {
        if rest == "/models" && is_v1beta {
            return Some(GeminiRoute::ListModels);
        }
        if let Some(raw_model) = rest.strip_prefix("/models/")
            && !raw_model.contains(':')
            && !raw_model.to_ascii_lowercase().contains("%3a")
            && is_valid_model_segment(raw_model)
        {
            return Some(GeminiRoute::GetModel {
                model: raw_model.to_string(),
            });
        }
        return None;
    }

    if *method == Method::POST
        && let Some(after_models) = rest.strip_prefix("/models/")
    {
        let (raw_model, action) = split_model_action(after_models)?;
        if !is_valid_model_segment(raw_model) {
            return None;
        }
        return match action {
            "generateContent" => Some(GeminiRoute::GenerateContent {
                model: raw_model.to_string(),
                stream: false,
            }),
            "streamGenerateContent" => Some(GeminiRoute::GenerateContent {
                model: raw_model.to_string(),
                stream: true,
            }),
            "countTokens" => Some(GeminiRoute::CountTokens {
                model: raw_model.to_string(),
            }),
            _ => None,
        };
    }

    None
}

fn split_model_action(segment: &str) -> Option<(&str, &str)> {
    if let Some((model, action)) = segment.rsplit_once(':') {
        return Some((model, action));
    }
    let lower = segment.to_ascii_lowercase();
    let idx = lower.rfind("%3a")?;
    Some((&segment[..idx], &segment[idx + 3..]))
}

fn is_valid_model_segment(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 256
        && !model.contains('/')
        && !model.contains('\\')
        && !model.contains("..")
        && !model.contains('?')
        && !model.contains('#')
        && !model
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
}

/// Detect whether a client calling `/v1/models` is using Gemini conventions.
pub fn is_gemini_client_request<B>(req: &Request<B>) -> bool {
    req.uri().path().starts_with("/v1beta/")
        || req.headers().contains_key(&X_GOOG_API_KEY)
        || (extract_query_api_key(req.uri()).is_some()
            && !req.headers().contains_key(AUTHORIZATION)
            && !req.headers().contains_key(&X_API_KEY))
}

/// Extract inbound gateway credentials from Gemini requests (`x-goog-api-key`,
/// `x-api-key`, `Authorization: Bearer`, or `?key=...`).
pub fn api_key_token<B>(req: &Request<B>) -> Option<String> {
    if let Some(raw) = req
        .headers()
        .get(&X_GOOG_API_KEY)
        .and_then(|value| value.to_str().ok())
    {
        let raw = raw.trim();
        if !raw.is_empty() {
            return Some(raw.to_string());
        }
    }
    if let Some(raw) = req
        .headers()
        .get(&X_API_KEY)
        .and_then(|value| value.to_str().ok())
    {
        let raw = raw.trim();
        if !raw.is_empty() {
            return Some(raw.to_string());
        }
    }
    if let Some(raw) = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|value| !value.is_empty())
    {
        return Some(raw.to_string());
    }
    extract_query_api_key(req.uri())
}

pub fn extract_query_api_key(uri: &Uri) -> Option<String> {
    let query = uri.query()?;
    for pair in query.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            continue;
        };
        if name.eq_ignore_ascii_case("key") {
            let decoded = percent_decode(value);
            let trimmed = decoded.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%'
            && idx + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[idx + 1]), hex_val(bytes[idx + 2]))
        {
            out.push((hi << 4) | lo);
            idx += 3;
            continue;
        }
        out.push(bytes[idx]);
        idx += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Remove any `key` query parameter before forwarding requests upstream so the
/// gateway client key is never leaked to Gemini upstreams or access logs.
pub fn strip_key_query(query: Option<&str>) -> Option<String> {
    let query = query?;
    let kept = query
        .split('&')
        .filter(|segment| {
            if segment.is_empty() {
                return false;
            }
            let name = segment.split_once('=').map_or(*segment, |(name, _)| name);
            !name.eq_ignore_ascii_case("key")
        })
        .collect::<Vec<_>>();
    if kept.is_empty() {
        None
    } else {
        Some(kept.join("&"))
    }
}

pub fn is_sse_query(query: Option<&str>) -> bool {
    let Some(query) = query else {
        return false;
    };
    query.split('&').any(|segment| {
        segment.split_once('=').is_some_and(|(name, value)| {
            name.eq_ignore_ascii_case("alt") && value.eq_ignore_ascii_case("sse")
        })
    })
}

/// Gemini upstream credentials always use `x-goog-api-key`.
pub fn apply_upstream_auth(headers: &mut HeaderMap, secret: &str) {
    headers.remove(AUTHORIZATION);
    headers.remove(&X_API_KEY);
    headers.remove(&X_GOOG_API_KEY);
    if let Ok(value) = HeaderValue::from_str(secret) {
        headers.insert(X_GOOG_API_KEY, value);
    }
}

pub fn normalize_model_id(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed.strip_prefix("models/").unwrap_or(trimmed)
}

pub fn upstream_model_path(
    upstream_model: &str,
    action: GeminiAction,
    query: Option<&str>,
) -> String {
    let model = normalize_model_id(upstream_model);
    let base = format!("/models/{model}:{}", action.suffix());
    match strip_key_query(query) {
        Some(sanitized) => format!("{base}?{sanitized}"),
        None => base,
    }
}

pub fn extract_model_ids(parsed: &Value) -> Vec<String> {
    let mut models = [parsed.get("models"), parsed.get("data")]
        .into_iter()
        .flatten()
        .filter_map(Value::as_array)
        .flat_map(|items| items.iter())
        .filter_map(|item| {
            item.get("name")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
        })
        .map(normalize_model_id)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    models.sort();
    models.dedup();
    models
}

pub fn error_status_string(status: StatusCode) -> &'static str {
    match status.as_u16() {
        400 | 413 => "INVALID_ARGUMENT",
        401 => "UNAUTHENTICATED",
        403 => "PERMISSION_DENIED",
        404 => "NOT_FOUND",
        429 => "RESOURCE_EXHAUSTED",
        500 => "INTERNAL",
        502 | 503 => "UNAVAILABLE",
        504 => "DEADLINE_EXCEEDED",
        _ => "UNKNOWN",
    }
}

/// Parse Gemini `usageMetadata` into gateway `Usage`.
///
/// In Google's Gemini API:
/// - `promptTokenCount` includes `cachedContentTokenCount`.
/// - `candidatesTokenCount` excludes `thoughtsTokenCount`, while both are billed
///   at output token rates and `little-gate` stores `output_tokens` as total
///   output (including `reasoning_output_tokens`).
pub fn parse_usage(value: &Value) -> Option<Usage> {
    if let Some(items) = value.as_array() {
        return items.iter().rev().find_map(parse_usage);
    }
    let meta = value
        .get("usageMetadata")
        .filter(|item| item.is_object())
        .or_else(|| value.get("promptTokenCount").is_some().then_some(value))?;
    let prompt = meta
        .get("promptTokenCount")
        .and_then(Value::as_i64)
        .filter(|n| *n >= 0)?;
    let tool_use_prompt = meta
        .get("toolUsePromptTokenCount")
        .and_then(Value::as_i64)
        .filter(|n| *n >= 0)
        .unwrap_or(0);
    let cached = meta
        .get("cachedContentTokenCount")
        .and_then(Value::as_i64)
        .filter(|n| *n >= 0)
        .unwrap_or(0);
    let candidates = meta
        .get("candidatesTokenCount")
        .and_then(Value::as_i64)
        .filter(|n| *n >= 0)
        .unwrap_or(0);
    let thoughts = meta
        .get("thoughtsTokenCount")
        .and_then(Value::as_i64)
        .filter(|n| *n >= 0)
        .unwrap_or(0);

    let total_prompt = prompt.saturating_add(tool_use_prompt);
    Some(Usage {
        input_tokens: total_prompt.saturating_sub(cached).max(0),
        output_tokens: candidates.saturating_add(thoughts),
        cache_read_input_tokens: cached,
        cache_creation_input_tokens: 0,
        reasoning_output_tokens: thoughts,
    })
}

pub fn reasoning_effort(object: &Map<String, Value>) -> Option<String> {
    let thinking = object
        .get("generationConfig")
        .and_then(|config| config.get("thinkingConfig"))
        .or_else(|| {
            object
                .get("generation_config")
                .and_then(|config| config.get("thinking_config"))
        })?;
    if let Some(level) = thinking
        .get("thinkingLevel")
        .or_else(|| thinking.get("thinking_level"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.len() <= 64)
    {
        return Some(level.to_ascii_lowercase());
    }
    let budget = thinking
        .get("thinkingBudget")
        .or_else(|| thinking.get("thinking_budget"))
        .and_then(Value::as_i64)?;
    if budget == 0 {
        return None;
    }
    if budget < 0 {
        return Some("auto".to_string());
    }
    Some(
        if budget <= 2048 {
            "low"
        } else if budget <= 8192 {
            "medium"
        } else {
            "high"
        }
        .to_string(),
    )
}

pub fn has_output(value: &Value) -> bool {
    let Some(candidates) = value.get("candidates").and_then(Value::as_array) else {
        return false;
    };
    candidates.iter().any(|candidate| {
        candidate
            .pointer("/content/parts")
            .and_then(Value::as_array)
            .is_some_and(|parts| {
                parts.iter().any(|part| {
                    part.get("text")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty())
                        || part
                            .get("functionCall")
                            .and_then(|call| call.get("name"))
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty())
                        || part
                            .get("executableCode")
                            .and_then(|code| code.get("code"))
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty())
                        || part
                            .get("inlineData")
                            .and_then(|data| data.get("data"))
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty())
                })
            })
    })
}

pub fn model_entry_json(model_id: &str) -> Value {
    let clean = normalize_model_id(model_id);
    serde_json::json!({
        "name": format!("models/{clean}"),
        "displayName": clean,
        "supportedGenerationMethods": ["generateContent", "countTokens"],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_v1beta_and_v1_gemini_routes() {
        assert_eq!(
            parse_route(&Method::GET, "/v1beta/models"),
            Some(GeminiRoute::ListModels)
        );
        assert_eq!(parse_route(&Method::GET, "/v1/models"), None);
        assert_eq!(
            parse_route(&Method::GET, "/v1beta/models/gemini-2.5-pro"),
            Some(GeminiRoute::GetModel {
                model: "gemini-2.5-pro".to_string()
            })
        );
        assert_eq!(
            parse_route(
                &Method::POST,
                "/v1beta/models/gemini-2.5-pro:generateContent"
            ),
            Some(GeminiRoute::GenerateContent {
                model: "gemini-2.5-pro".to_string(),
                stream: false,
            })
        );
        assert_eq!(
            parse_route(
                &Method::POST,
                "/v1/models/gemini-2.5-flash%3AstreamGenerateContent"
            ),
            Some(GeminiRoute::GenerateContent {
                model: "gemini-2.5-flash".to_string(),
                stream: true,
            })
        );
        assert_eq!(
            parse_route(&Method::POST, "/v1beta/models/gemini-2.5-pro:countTokens"),
            Some(GeminiRoute::CountTokens {
                model: "gemini-2.5-pro".to_string()
            })
        );
        assert_eq!(
            parse_route(&Method::POST, "/v1beta/models/../etc:generateContent"),
            None
        );
    }

    #[test]
    fn strips_key_query_and_preserves_alt_sse() {
        assert_eq!(
            strip_key_query(Some("key=secret&alt=sse&prettyPrint=false")).as_deref(),
            Some("alt=sse&prettyPrint=false")
        );
        assert_eq!(strip_key_query(Some("key=secret")), None);
        assert!(is_sse_query(Some("key=secret&alt=sse")));
        assert!(!is_sse_query(Some("key=secret")));
        assert_eq!(
            upstream_model_path(
                "models/gemini-2.5-pro",
                GeminiAction::StreamGenerateContent,
                Some("key=client-key&alt=sse")
            ),
            "/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        );
    }

    #[test]
    fn upstream_auth_uses_x_goog_api_key_only() {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer client"));
        headers.insert(X_API_KEY, HeaderValue::from_static("client-x"));
        headers.insert(X_GOOG_API_KEY, HeaderValue::from_static("client-g"));

        apply_upstream_auth(&mut headers, "AIza-upstream");

        assert_eq!(headers.get(&X_GOOG_API_KEY).unwrap(), "AIza-upstream");
        assert!(headers.get(AUTHORIZATION).is_none());
        assert!(headers.get(&X_API_KEY).is_none());
    }

    #[test]
    fn usage_splits_cached_input_and_combines_candidate_and_thought_output() {
        let usage = parse_usage(&json!({
            "usageMetadata": {
                "promptTokenCount": 1250,
                "cachedContentTokenCount": 1024,
                "candidatesTokenCount": 150,
                "thoughtsTokenCount": 300,
                "totalTokenCount": 1700
            }
        }))
        .expect("usage");
        assert_eq!(usage.input_tokens, 226);
        assert_eq!(usage.cache_read_input_tokens, 1024);
        assert_eq!(usage.cache_creation_input_tokens, 0);
        assert_eq!(usage.output_tokens, 450);
        assert_eq!(usage.reasoning_output_tokens, 300);
    }

    #[test]
    fn usage_reads_last_entry_in_json_stream_array() {
        let usage = parse_usage(&json!([
            {"candidates": [{"content": {"parts": [{"text": "he"}]}}]},
            {
                "candidates": [{"content": {"parts": [{"text": "llo"}]}, "finishReason": "STOP"}],
                "usageMetadata": {
                    "promptTokenCount": 20,
                    "candidatesTokenCount": 5,
                    "totalTokenCount": 25
                }
            }
        ]))
        .expect("usage");
        assert_eq!(usage.input_tokens, 20);
        assert_eq!(usage.output_tokens, 5);
    }

    #[test]
    fn extracts_gemini_model_ids_without_models_prefix() {
        let ids = extract_model_ids(&json!({
            "models": [
                {"name": "models/gemini-2.5-pro"},
                {"name": "models/gemini-2.5-flash"},
                {"name": "gemini-2.5-pro"}
            ]
        }));
        assert_eq!(ids, vec!["gemini-2.5-flash", "gemini-2.5-pro"]);
    }

    #[test]
    fn reads_gemini_thinking_level_and_budget() {
        assert_eq!(
            reasoning_effort(
                json!({"generationConfig": {"thinkingConfig": {"thinkingLevel": "HIGH"}}})
                    .as_object()
                    .unwrap()
            )
            .as_deref(),
            Some("high")
        );
        assert_eq!(
            reasoning_effort(
                json!({"generationConfig": {"thinkingConfig": {"thinkingBudget": 1024}}})
                    .as_object()
                    .unwrap()
            )
            .as_deref(),
            Some("low")
        );
        assert_eq!(
            reasoning_effort(
                json!({"generationConfig": {"thinkingConfig": {"thinkingBudget": -1}}})
                    .as_object()
                    .unwrap()
            )
            .as_deref(),
            Some("auto")
        );
        assert!(
            reasoning_effort(
                json!({"generationConfig": {"thinkingConfig": {"thinkingBudget": 0}}})
                    .as_object()
                    .unwrap()
            )
            .is_none()
        );
    }

    #[test]
    fn detects_gemini_output_parts() {
        assert!(!has_output(
            &json!({"candidates": [{"content": {"parts": [{"text": ""}]}}]})
        ));
        assert!(has_output(
            &json!({"candidates": [{"content": {"parts": [{"text": "hi"}]}}]})
        ));
        assert!(has_output(
            &json!({"candidates": [{"content": {"parts": [{"functionCall": {"name": "search"}}]}}]})
        ));
    }
}
