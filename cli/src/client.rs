use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::{CliError, CliResult};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BootstrapKeyInfo {
    pub id: i64,
    pub name: String,
    pub expires_at_ms: Option<i64>,
    pub usage_limit: Option<serde_json::Value>,
    pub allowed_provider_count: usize,
}

impl BootstrapInfo {
    pub fn has_protocol_metadata(&self) -> bool {
        // The legacy /v1/models fallback synthesizes both fields and guesses OpenAI protocols.
        self.key.id != 0 || self.server_version != "unknown"
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BootstrapEndpoints {
    pub openai: String,
    pub anthropic: String,
    pub gemini: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BootstrapModel {
    pub id: String,
    pub protocols: Vec<String>,
    #[serde(default)]
    pub is_route_rule: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BootstrapInfo {
    pub server_version: String,
    pub key: BootstrapKeyInfo,
    pub endpoints: BootstrapEndpoints,
    pub models: Vec<BootstrapModel>,
}

#[derive(Serialize, Deserialize)]
pub struct CodexCatalog {
    pub models: Vec<serde_json::Value>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ExchangeResponse {
    pub api_key: String,
    pub key_id: i64,
    pub name: String,
    #[serde(default)]
    pub expires_at_ms: Option<i64>,
}

pub struct FaroClient {
    agent: ureq::Agent,
}

impl FaroClient {
    pub fn new(timeout_secs: u64) -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(timeout_secs)))
            .http_status_as_error(false)
            .build();
        Self {
            agent: config.into(),
        }
    }

    pub fn exchange_pkce_code(
        &self,
        gateway_url: &str,
        code: &str,
        code_verifier: &str,
    ) -> CliResult<ExchangeResponse> {
        let url = format!(
            "{}/api/v1/cli-auth/exchange",
            gateway_url.trim_end_matches('/')
        );
        let payload = serde_json::json!({
            "code": code,
            "code_verifier": code_verifier,
        });
        let mut resp = self
            .agent
            .post(&url)
            .header(
                "User-Agent",
                concat!("faro-cli/", env!("CARGO_PKG_VERSION")),
            )
            .send_json(&payload)
            .map_err(|err| CliError::new(format!("failed to connect to {url}: {err}")))?;

        let status = resp.status().as_u16();
        let body = resp
            .body_mut()
            .read_to_string()
            .map_err(|err| CliError::new(format!("failed to read exchange response: {err}")))?;
        if !(200..300).contains(&status) {
            return Err(CliError::new(format!(
                "gateway rejected CLI authorization exchange (HTTP {status}): {}",
                extract_error_message(&body)
            )));
        }
        serde_json::from_str::<ExchangeResponse>(&body)
            .map_err(|err| CliError::new(format!("invalid exchange JSON from gateway: {err}")))
    }

    pub fn fetch_bootstrap(
        &self,
        gateway_url: &str,
        api_key: &str,
    ) -> CliResult<(BootstrapInfo, u128)> {
        let base = gateway_url.trim_end_matches('/').trim_end_matches("/v1");
        let url = format!("{base}/v1/faro/bootstrap");
        let start = Instant::now();
        let mut resp = self
            .agent
            .get(&url)
            .header("Authorization", &format!("Bearer {api_key}"))
            .header(
                "User-Agent",
                concat!("faro-cli/", env!("CARGO_PKG_VERSION")),
            )
            .call()
            .map_err(|err| CliError::new(format!("failed to reach {url}: {err}")))?;
        let elapsed_ms = start.elapsed().as_millis();
        let status = resp.status().as_u16();
        let body = resp
            .body_mut()
            .read_to_string()
            .map_err(|err| CliError::new(format!("failed to read bootstrap response: {err}")))?;

        if status == 404 {
            // Graceful fallback for older gateways that only expose /v1/models.
            return self.fetch_legacy_models_as_bootstrap(base, api_key, elapsed_ms);
        }
        if status == 401 || status == 403 {
            return Err(CliError::new(format!(
                "Faro API key was rejected (HTTP {status}): {}. Run `faro login` to re-authenticate.",
                extract_error_message(&body)
            )));
        }
        if !(200..300).contains(&status) {
            return Err(CliError::new(format!(
                "gateway returned HTTP {status} from /v1/faro/bootstrap: {}",
                extract_error_message(&body)
            )));
        }
        let info = serde_json::from_str::<BootstrapInfo>(&body)
            .map_err(|err| CliError::new(format!("invalid bootstrap JSON: {err}")))?;
        Ok((info, elapsed_ms))
    }

    pub fn fetch_codex_models(
        &self,
        base_v1: &str,
        api_key: &str,
        version: &str,
    ) -> CliResult<CodexCatalog> {
        let mut response = self
            .agent
            .get(format!("{base_v1}/models"))
            .query("client_version", version)
            .header("Authorization", &format!("Bearer {api_key}"))
            .call()
            .map_err(|err| CliError::new(format!("failed to fetch Codex catalog: {err}")))?;
        if !response.status().is_success() {
            return Err(CliError::new(format!(
                "gateway rejected Codex catalog request (HTTP {})",
                response.status().as_u16()
            )));
        }
        response
            .body_mut()
            .read_json()
            .map_err(|err| CliError::new(format!("invalid Codex catalog: {err}")))
    }

    fn fetch_legacy_models_as_bootstrap(
        &self,
        base: &str,
        api_key: &str,
        elapsed_ms: u128,
    ) -> CliResult<(BootstrapInfo, u128)> {
        let url = format!("{base}/v1/models");
        let mut resp = self
            .agent
            .get(&url)
            .header("Authorization", &format!("Bearer {api_key}"))
            .call()
            .map_err(|err| CliError::new(format!("failed to reach {url}: {err}")))?;
        let status = resp.status().as_u16();
        let body = resp
            .body_mut()
            .read_to_string()
            .map_err(|err| CliError::new(format!("failed to read /v1/models response: {err}")))?;
        if !(200..300).contains(&status) {
            return Err(CliError::new(format!(
                "gateway rejected credentials (HTTP {status}): {}",
                extract_error_message(&body)
            )));
        }
        let parsed: serde_json::Value = serde_json::from_str(&body)?;
        let models = parsed
            .get("data")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("id").and_then(|v| v.as_str()))
                    .map(|id| BootstrapModel {
                        id: id.to_string(),
                        protocols: vec!["chat_completions".to_string(), "responses".to_string()],
                        is_route_rule: false,
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok((
            BootstrapInfo {
                server_version: "unknown".to_string(),
                key: BootstrapKeyInfo {
                    id: 0,
                    name: "api-key".to_string(),
                    expires_at_ms: None,
                    usage_limit: None,
                    allowed_provider_count: 0,
                },
                endpoints: BootstrapEndpoints {
                    openai: "/v1".to_string(),
                    anthropic: String::new(),
                    gemini: "/v1beta".to_string(),
                },
                models,
            },
            elapsed_ms,
        ))
    }

    pub fn health_check(&self, gateway_url: &str) -> CliResult<u128> {
        let url = format!("{}/healthz", gateway_url.trim_end_matches('/'));
        let start = Instant::now();
        let resp = self
            .agent
            .get(&url)
            .call()
            .map_err(|err| CliError::new(format!("health check failed for {url}: {err}")))?;
        let elapsed_ms = start.elapsed().as_millis();
        let status = resp.status().as_u16();
        if status != 200 {
            return Err(CliError::new(format!(
                "gateway health check returned HTTP {status}"
            )));
        }
        Ok(elapsed_ms)
    }
}

fn extract_error_message(raw: &str) -> String {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) {
        if let Some(msg) = value.pointer("/error/message").and_then(|v| v.as_str()) {
            return msg.to_string();
        }
        if let Some(msg) = value.get("error").and_then(|v| v.as_str()) {
            return msg.to_string();
        }
        if let Some(msg) = value.get("message").and_then(|v| v.as_str()) {
            return msg.to_string();
        }
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "empty response".to_string()
    } else {
        trimmed.chars().take(240).collect()
    }
}
