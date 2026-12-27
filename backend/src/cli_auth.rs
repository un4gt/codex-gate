use std::collections::HashMap;

use aes_gcm::aead::OsRng;
use aes_gcm::aead::rand_core::RngCore;
use base64::Engine;
use hyper::body::Incoming;
use hyper::header::{CACHE_CONTROL, HeaderValue};
use hyper::{Request, StatusCode};
use parking_lot::Mutex;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::api_key_usage::ApiKeyLimit;
use crate::http::{self, HttpResponse};
use crate::state::SharedState;
use crate::util;

const CLI_AUTH_TTL_MS: i64 = 5 * 60 * 1000;
const MAX_PENDING_CLI_AUTH: usize = 256;

#[derive(Clone, Debug)]
pub struct PendingCliAuth {
    pub code_challenge: String,
    pub name: String,
    pub enabled: bool,
    pub expires_at_ms: Option<i64>,
    pub log_enabled: bool,
    pub usage_limit: Option<ApiKeyLimit>,
    pub allowed_provider_ids: Option<Vec<i64>>,
    pub created_at_ms: i64,
    pub code_expires_at_ms: i64,
}

#[derive(Default)]
pub struct CliAuthManager {
    pending: Mutex<HashMap<String, PendingCliAuth>>,
}

impl CliAuthManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn approve(&self, mut entry: PendingCliAuth, now_ms: i64) -> (String, i64) {
        let code = generate_auth_code();
        let expires_at_ms = now_ms.saturating_add(CLI_AUTH_TTL_MS);
        entry.created_at_ms = now_ms;
        entry.code_expires_at_ms = expires_at_ms;

        let mut pending = self.pending.lock();
        pending.retain(|_, item| item.code_expires_at_ms > now_ms);
        while pending.len() >= MAX_PENDING_CLI_AUTH {
            let oldest_key = pending
                .iter()
                .min_by_key(|(_, item)| item.created_at_ms)
                .map(|(k, _)| k.clone());
            if let Some(key) = oldest_key {
                pending.remove(&key);
            } else {
                break;
            }
        }
        pending.insert(code.clone(), entry);
        (code, expires_at_ms)
    }

    pub fn consume_and_verify(
        &self,
        code: &str,
        code_verifier: &str,
        now_ms: i64,
    ) -> Result<PendingCliAuth, &'static str> {
        let entry = {
            let mut pending = self.pending.lock();
            pending.retain(|_, item| item.code_expires_at_ms > now_ms);
            pending.remove(code)
        };
        let Some(entry) = entry else {
            return Err("invalid or expired authorization code");
        };
        if now_ms > entry.code_expires_at_ms {
            return Err("invalid or expired authorization code");
        }
        if !verify_pkce_s256(code_verifier, &entry.code_challenge) {
            return Err("invalid PKCE code verifier");
        }
        Ok(entry)
    }
}

fn generate_auth_code() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    format!("faro_auth_{encoded}")
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&a, &b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

pub fn validate_code_challenge(challenge: &str) -> Result<(), &'static str> {
    if challenge.len() != 43 {
        return Err("code_challenge must be a 43-character base64url SHA-256 digest");
    }
    if !challenge
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("code_challenge contains invalid characters");
    }
    Ok(())
}

pub fn verify_pkce_s256(code_verifier: &str, expected_challenge: &str) -> bool {
    if !(43..=128).contains(&code_verifier.len()) {
        return false;
    }
    if !code_verifier
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
    {
        return false;
    }
    let digest = Sha256::digest(code_verifier.as_bytes());
    let computed = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
    constant_time_eq(computed.as_bytes(), expected_challenge.as_bytes())
}

fn with_no_store(mut resp: HttpResponse) -> HttpResponse {
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

#[derive(Debug, Deserialize)]
struct ApproveCliAuthReq {
    code_challenge: String,
    #[serde(default)]
    code_challenge_method: Option<String>,
    name: String,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    usage_limit: Option<ApiKeyLimit>,
    #[serde(default, alias = "expiresAtMs")]
    expires_at_ms: Option<i64>,
    #[serde(default, alias = "logEnabled")]
    log_enabled: Option<bool>,
    #[serde(default)]
    allowed_provider_ids: Option<Vec<i64>>,
}

#[derive(Debug, Deserialize)]
struct ExchangeCliAuthReq {
    code: String,
    code_verifier: String,
}

pub async fn handle_approve(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let (_, body, _) =
        match http::read_json_limited::<ApproveCliAuthReq>(req, state.config.max_request_bytes)
            .await
        {
            Ok(v) => v,
            Err(resp) => return with_no_store(*resp),
        };

    let method = body.code_challenge_method.as_deref().unwrap_or("S256");
    if method != "S256" {
        return with_no_store(http::json_error(
            StatusCode::BAD_REQUEST,
            "code_challenge_method must be S256",
        ));
    }
    if let Err(msg) = validate_code_challenge(body.code_challenge.trim()) {
        return with_no_store(http::json_error(StatusCode::BAD_REQUEST, msg));
    }
    let name = body.name.trim();
    if name.is_empty() || name.chars().count() > 120 {
        return with_no_store(http::json_error(
            StatusCode::BAD_REQUEST,
            "name must be between 1 and 120 characters",
        ));
    }
    if body.usage_limit.is_some_and(|limit| !limit.is_positive()) {
        return with_no_store(http::json_error(
            StatusCode::BAD_REQUEST,
            "usage limit must be greater than zero",
        ));
    }
    if let Some(ids) = body.allowed_provider_ids.as_deref()
        && let Err(resp) = crate::admin::validate_allowed_upstreams(&state, ids).await
    {
        return with_no_store(*resp);
    }

    let now_ms = util::now_ms();
    let (code, expires_at_ms) = state.cli_auth.approve(
        PendingCliAuth {
            code_challenge: body.code_challenge.trim().to_string(),
            name: name.to_string(),
            enabled: body.enabled.unwrap_or(true),
            expires_at_ms: body.expires_at_ms,
            log_enabled: body.log_enabled.unwrap_or(true),
            usage_limit: body.usage_limit,
            allowed_provider_ids: body.allowed_provider_ids,
            created_at_ms: now_ms,
            code_expires_at_ms: now_ms,
        },
        now_ms,
    );

    with_no_store(http::json(
        StatusCode::OK,
        &serde_json::json!({
            "code": code,
            "expires_at_ms": expires_at_ms,
        }),
    ))
}

pub async fn handle_exchange(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let (_, body, _) =
        match http::read_json_limited::<ExchangeCliAuthReq>(req, state.config.max_request_bytes)
            .await
        {
            Ok(v) => v,
            Err(resp) => return with_no_store(*resp),
        };

    let code = body.code.trim();
    let code_verifier = body.code_verifier.trim();
    if code.is_empty() || code_verifier.is_empty() {
        return with_no_store(http::json_error(
            StatusCode::BAD_REQUEST,
            "code and code_verifier are required",
        ));
    }

    let now_ms = util::now_ms();
    let entry = match state
        .cli_auth
        .consume_and_verify(code, code_verifier, now_ms)
    {
        Ok(entry) => entry,
        Err(msg) => return with_no_store(http::json_error(StatusCode::BAD_REQUEST, msg)),
    };

    let minted = match crate::admin::mint_api_key(
        &state,
        crate::admin::MintApiKeyParams {
            name: entry.name,
            enabled: entry.enabled,
            expires_at_ms: entry.expires_at_ms,
            log_enabled: entry.log_enabled,
            usage_limit: entry.usage_limit,
            policy_limits: None,
            provider_group_ids: None,
            allowed_provider_ids: entry.allowed_provider_ids.clone(),
        },
    )
    .await
    {
        Ok(v) => v,
        Err(resp) => return with_no_store(*resp),
    };

    with_no_store(http::json(
        StatusCode::OK,
        &serde_json::json!({
            "api_key": minted.api_key,
            "key_id": minted.id,
            "name": minted.name,
            "enabled": minted.enabled,
            "expires_at_ms": minted.expires_at_ms,
            "created_at_ms": minted.created_at_ms,
            "allowed_provider_ids": entry.allowed_provider_ids,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s256_challenge(verifier: &str) -> String {
        let digest = Sha256::digest(verifier.as_bytes());
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
    }

    #[test]
    fn pkce_s256_verification_and_single_use_consumption() {
        let verifier = "a".repeat(64);
        let challenge = s256_challenge(&verifier);
        assert!(validate_code_challenge(&challenge).is_ok());
        assert!(verify_pkce_s256(&verifier, &challenge));
        assert!(!verify_pkce_s256(&"b".repeat(64), &challenge));
        assert!(!verify_pkce_s256("too-short", &challenge));

        let manager = CliAuthManager::new();
        let entry = PendingCliAuth {
            code_challenge: challenge.clone(),
            name: "cli-devbox".to_string(),
            enabled: true,
            expires_at_ms: None,
            log_enabled: true,
            usage_limit: None,
            allowed_provider_ids: Some(vec![1]),
            created_at_ms: 0,
            code_expires_at_ms: 0,
        };

        // 1. Valid exchange succeeds once, second attempt is rejected (single-use).
        let (code, exp) = manager.approve(entry.clone(), 1_000);
        assert!(code.starts_with("faro_auth_"));
        assert_eq!(exp, 1_000 + CLI_AUTH_TTL_MS);
        let consumed = manager
            .consume_and_verify(&code, &verifier, 2_000)
            .expect("first exchange should succeed");
        assert_eq!(consumed.name, "cli-devbox");
        assert!(manager.consume_and_verify(&code, &verifier, 2_001).is_err());

        // 2. Wrong verifier burns the code immediately so brute-force fails even with right verifier next.
        let (code2, _) = manager.approve(entry.clone(), 10_000);
        assert!(
            manager
                .consume_and_verify(&code2, &"z".repeat(64), 10_500)
                .is_err()
        );
        assert!(
            manager
                .consume_and_verify(&code2, &verifier, 10_600)
                .is_err()
        );

        // 3. Expired code is rejected.
        let (code3, exp3) = manager.approve(entry, 20_000);
        assert!(
            manager
                .consume_and_verify(&code3, &verifier, exp3 + 1)
                .is_err()
        );
    }
}
