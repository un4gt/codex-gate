use std::cmp::Ordering;
use std::sync::LazyLock;
use std::time::Duration;

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper::header::{ACCEPT, CONTENT_LENGTH, USER_AGENT};
use hyper::{Method, Request, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::http::{self, HttpResponse};
use crate::state::SharedState;
use crate::upstream::UpstreamClient;
use crate::util;

pub const FALLBACK_CLIENT_VERSION: &str = "0.177.3";
pub const RUNTIME_SETTING_KEY: &str = "codex_client_version";
pub const SYNC_INTERVAL_SECS: u64 = 6 * 60 * 60;

const SYNC_INTERVAL_MS: i64 = (SYNC_INTERVAL_SECS as i64) * 1_000;
const FAILED_RETRY_INTERVAL_MS: i64 = 15 * 60 * 1_000;
const SYNC_POLL_TICK: Duration = Duration::from_secs(60);
const SYNC_TIMEOUT: Duration = Duration::from_secs(20);
const GITHUB_LATEST_RELEASE_URL: &str = "https://api.github.com/repos/openai/codex/releases/latest";
const GITHUB_RECENT_RELEASES_URL: &str =
    "https://api.github.com/repos/openai/codex/releases?per_page=30";
const TAG_PREFIX: &str = "rust-v";
const MAX_VERSION_LEN: usize = 64;
const LATEST_BODY_MAX_BYTES: usize = 2 * 1024 * 1024;
const LIST_BODY_MAX_BYTES: usize = 16 * 1024 * 1024;
const GITHUB_USER_AGENT: &str = "faro";

static SYNC_GATE: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CodexClientVersionConfig {
    pub auto_sync: bool,
    pub manual_version: Option<String>,
    pub synced_version: Option<String>,
    pub synced_at_ms: Option<i64>,
    pub last_attempt_at_ms: Option<i64>,
    pub last_error: Option<String>,
}

impl Default for CodexClientVersionConfig {
    fn default() -> Self {
        Self {
            auto_sync: true,
            manual_version: None,
            synced_version: None,
            synced_at_ms: None,
            last_attempt_at_ms: None,
            last_error: None,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodexClientVersionPatch {
    pub auto_sync: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_optional_nullable_string")]
    pub manual_version: Option<Option<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CodexClientVersionView {
    pub effective_version: String,
    pub source: &'static str,
    pub builtin_version: &'static str,
    pub auto_sync: bool,
    pub manual_version: Option<String>,
    pub synced_version: Option<String>,
    pub synced_at_ms: Option<i64>,
    pub last_attempt_at_ms: Option<i64>,
    pub last_error: Option<String>,
    pub sync_interval_secs: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct GitHubRelease {
    #[serde(default)]
    pub tag_name: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
}

fn deserialize_optional_nullable_string<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

impl CodexClientVersionConfig {
    pub fn from_env() -> Self {
        let auto_sync = std::env::var("CODEX_CLIENT_VERSION_AUTO_SYNC")
            .ok()
            .map(|raw| {
                let lowered = raw.trim().to_ascii_lowercase();
                !matches!(lowered.as_str(), "false" | "0" | "no" | "off")
            })
            .unwrap_or(true);
        let manual_version = std::env::var("CODEX_CLIENT_VERSION").ok().and_then(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            match normalize_version(trimmed) {
                Some(version) => Some(version),
                None => {
                    log::warn!(
                        "ignoring invalid CODEX_CLIENT_VERSION environment value: {trimmed:?}"
                    );
                    None
                }
            }
        });
        Self {
            auto_sync,
            manual_version,
            ..Self::default()
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if let Some(raw) = self.manual_version.as_deref()
            && !raw.trim().is_empty()
            && normalize_version(raw).is_none()
        {
            return Err("manual_version must look like 0.177.3 or 0.177.3-alpha.1".into());
        }
        if let Some(raw) = self.synced_version.as_deref()
            && !raw.trim().is_empty()
            && normalize_version(raw).is_none()
        {
            return Err("synced_version is invalid".into());
        }
        Ok(())
    }

    pub fn normalized(mut self) -> Result<Self, String> {
        self.manual_version = normalize_optional_field(self.manual_version, "manual_version")?;
        self.synced_version = normalize_optional_field(self.synced_version, "synced_version")?;
        self.last_error = self
            .last_error
            .map(|err| err.trim().to_string())
            .filter(|err| !err.is_empty());
        Ok(self)
    }

    pub fn apply_patch(&mut self, patch: CodexClientVersionPatch) -> Result<(), String> {
        if let Some(auto_sync) = patch.auto_sync {
            self.auto_sync = auto_sync;
        }
        if let Some(manual_version) = patch.manual_version {
            self.manual_version = normalize_optional_field(manual_version, "manual_version")?;
        }
        Ok(())
    }

    pub fn effective_version_with_source(&self) -> (String, &'static str) {
        if let Some(manual) = self.manual_version.as_deref().and_then(normalize_version) {
            return (manual, "manual");
        }
        if let Some(synced) = self.synced_version.as_deref().and_then(normalize_version)
            && compare_versions(&synced, FALLBACK_CLIENT_VERSION) != Ordering::Less
        {
            return (synced, "synced");
        }
        (FALLBACK_CLIENT_VERSION.to_string(), "builtin")
    }

    pub fn effective_version(&self) -> String {
        self.effective_version_with_source().0
    }

    pub fn view(&self) -> CodexClientVersionView {
        let (effective_version, source) = self.effective_version_with_source();
        CodexClientVersionView {
            effective_version,
            source,
            builtin_version: FALLBACK_CLIENT_VERSION,
            auto_sync: self.auto_sync,
            manual_version: self.manual_version.clone(),
            synced_version: self.synced_version.clone(),
            synced_at_ms: self.synced_at_ms,
            last_attempt_at_ms: self.last_attempt_at_ms,
            last_error: self.last_error.clone(),
            sync_interval_secs: SYNC_INTERVAL_SECS,
        }
    }
}

fn normalize_optional_field(
    raw: Option<String>,
    field_name: &str,
) -> Result<Option<String>, String> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let Some(normalized) = normalize_version(trimmed) else {
        return Err(format!(
            "{field_name} must look like 0.177.3 or 0.177.3-alpha.1"
        ));
    };
    Ok(Some(normalized))
}

/// Validates and normalizes an official Codex client version string such as
/// `0.177.3` or `0.178.0-alpha.1`. Rejects arbitrary header/query bytes.
pub fn normalize_version(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_VERSION_LEN || !trimmed.is_ascii() {
        return None;
    }
    let (core, prerelease) = match trimmed.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (trimmed, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if !(2..=4).contains(&parts.len()) {
        return None;
    }
    if parts
        .iter()
        .any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    if let Some(pre) = prerelease {
        if pre.is_empty() {
            return None;
        }
        let pre_parts: Vec<&str> = pre.split('.').collect();
        if pre_parts.iter().any(|part| {
            part.is_empty() || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }) {
            return None;
        }
    }
    Some(trimmed.to_string())
}

pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let (a_core, a_pre) = split_version(a);
    let (b_core, b_pre) = split_version(b);
    let len = a_core.len().max(b_core.len());
    for index in 0..len {
        let left = a_core.get(index).copied().unwrap_or(0);
        let right = b_core.get(index).copied().unwrap_or(0);
        match left.cmp(&right) {
            Ordering::Equal => continue,
            non_eq => return non_eq,
        }
    }
    match (a_pre, b_pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(left), Some(right)) => compare_prerelease(left, right),
    }
}

fn split_version(raw: &str) -> (Vec<u64>, Option<&str>) {
    let trimmed = raw.trim();
    let (core, pre) = match trimmed.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (trimmed, None),
    };
    let numbers = core
        .split('.')
        .map(|part| part.parse::<u64>().unwrap_or(0))
        .collect();
    (numbers, pre)
}

fn compare_prerelease(left: &str, right: &str) -> Ordering {
    let mut left_parts = left.split('.');
    let mut right_parts = right.split('.');
    loop {
        match (left_parts.next(), right_parts.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(l), Some(r)) => {
                let ord = match (l.parse::<u64>(), r.parse::<u64>()) {
                    (Ok(ln), Ok(rn)) => ln.cmp(&rn),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => l.cmp(r),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

pub fn extract_stable_release_version(releases: &[GitHubRelease]) -> Option<String> {
    let mut best: Option<String> = None;
    for release in releases {
        if release.draft || release.prerelease {
            continue;
        }
        let Some(raw) = release.tag_name.trim().strip_prefix(TAG_PREFIX) else {
            continue;
        };
        let Some(version) = normalize_version(raw) else {
            continue;
        };
        // Reject tagged prereleases even if GitHub's prerelease flag is unset.
        if version.contains('-') {
            continue;
        }
        if best
            .as_deref()
            .is_none_or(|current| compare_versions(&version, current) == Ordering::Greater)
        {
            best = Some(version);
        }
    }
    best
}

pub fn is_sync_due(cfg: &CodexClientVersionConfig, now_ms: i64) -> bool {
    if !cfg.auto_sync {
        return false;
    }
    let Some(last_attempt) = cfg.last_attempt_at_ms.or(cfg.synced_at_ms) else {
        return true;
    };
    let elapsed = now_ms.saturating_sub(last_attempt);
    if cfg.last_error.is_some() {
        return elapsed >= FAILED_RETRY_INTERVAL_MS;
    }
    elapsed >= SYNC_INTERVAL_MS
}

async fn fetch_github_json(
    client: &UpstreamClient,
    url: &str,
    timeout: Duration,
    max_bytes: usize,
    proxy_url: Option<&str>,
) -> Result<Bytes, String> {
    tokio::time::timeout(timeout, async {
        let request = Request::builder()
            .method(Method::GET)
            .uri(url)
            .header(ACCEPT, "application/vnd.github+json")
            .header(USER_AGENT, GITHUB_USER_AGENT)
            .header("X-GitHub-Api-Version", "2022-11-28")
            .body(Full::new(Bytes::new()))
            .map_err(|err| err.to_string())?;
        let response = client
            .request_with_proxy(request, proxy_url)
            .await
            .map_err(|err| format!("GitHub release request failed: {err}"))?;
        if !response.status().is_success() {
            return Err(format!("GitHub API returned status {}", response.status()));
        }
        if response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
            .is_some_and(|size| size > max_bytes as u64)
        {
            return Err("GitHub release response exceeds size limit".into());
        }
        Limited::new(response.into_body(), max_bytes)
            .collect()
            .await
            .map_err(|err| format!("failed reading GitHub release response: {err}"))
            .map(|collected| collected.to_bytes())
    })
    .await
    .map_err(|_| "GitHub release request timed out".to_string())?
}

async fn fetch_latest_stable_version_from(
    client: &UpstreamClient,
    latest_url: &str,
    list_url: &str,
    timeout: Duration,
    proxy_url: Option<&str>,
) -> Result<String, String> {
    let mut latest_error: Option<String> = None;
    match fetch_github_json(
        client,
        latest_url,
        timeout,
        LATEST_BODY_MAX_BYTES,
        proxy_url,
    )
    .await
    {
        Ok(bytes) => match serde_json::from_slice::<GitHubRelease>(&bytes) {
            Ok(release) => {
                if let Some(version) = extract_stable_release_version(&[release]) {
                    return Ok(version);
                }
            }
            Err(err) => {
                latest_error = Some(format!("invalid GitHub latest release JSON: {err}"));
            }
        },
        Err(err) => {
            latest_error = Some(err);
        }
    }

    match fetch_github_json(client, list_url, timeout, LIST_BODY_MAX_BYTES, proxy_url).await {
        Ok(bytes) => {
            let releases = serde_json::from_slice::<Vec<GitHubRelease>>(&bytes)
                .map_err(|err| format!("invalid GitHub releases list JSON: {err}"))?;
            extract_stable_release_version(&releases)
                .ok_or_else(|| "no stable rust-v* release found in openai/codex".to_string())
        }
        Err(err) => Err(latest_error.unwrap_or(err)),
    }
}

pub async fn sync_now(state: &SharedState) -> Result<CodexClientVersionView, String> {
    let _guard = SYNC_GATE.lock().await;

    if let Ok(loaded) =
        crate::runtime_settings::RuntimeSettings::load(&state.config, &state.db).await
    {
        state
            .runtime_settings
            .replace_codex_client_version(loaded.codex_client_version_config());
    }

    let global_proxy = state.runtime_settings.outbound_proxy_url();
    let fetched = fetch_latest_stable_version_from(
        &state.upstream,
        GITHUB_LATEST_RELEASE_URL,
        GITHUB_RECENT_RELEASES_URL,
        SYNC_TIMEOUT,
        global_proxy.as_deref(),
    )
    .await;

    let now_ms = util::now_ms();
    let mut next = state.runtime_settings.codex_client_version_config();
    next.last_attempt_at_ms = Some(now_ms);

    match fetched {
        Ok(latest) => {
            let should_advance = next
                .synced_version
                .as_deref()
                .is_none_or(|current| compare_versions(&latest, current) == Ordering::Greater);
            if should_advance {
                log::info!(
                    "synced Codex client version from openai/codex: {:?} -> {}",
                    next.synced_version,
                    latest
                );
                next.synced_version = Some(latest);
            }
            next.synced_at_ms = Some(now_ms);
            next.last_error = None;
            state
                .runtime_settings
                .save_codex_client_version(&state.db, next.clone(), now_ms)
                .await?;
            Ok(next.view())
        }
        Err(err) => {
            log::warn!("Codex client version sync failed: {err}");
            next.last_error = Some(err.clone());
            if let Err(save_err) = state
                .runtime_settings
                .save_codex_client_version(&state.db, next, now_ms)
                .await
            {
                log::warn!("failed to persist Codex version sync error: {save_err}");
            }
            Err(err)
        }
    }
}

pub fn spawn(state: SharedState) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(SYNC_POLL_TICK);
        loop {
            interval.tick().await;
            if let Ok(loaded) =
                crate::runtime_settings::RuntimeSettings::load(&state.config, &state.db).await
            {
                state
                    .runtime_settings
                    .replace_codex_client_version(loaded.codex_client_version_config());
            }
            let cfg = state.runtime_settings.codex_client_version_config();
            if is_sync_due(&cfg, util::now_ms()) {
                let _ = sync_now(&state).await;
            }
        }
    });
}

pub async fn handle(req: Request<hyper::body::Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path().to_string();
    let method = req.method().clone();
    match (method, path.as_str()) {
        (Method::GET, "/api/v1/codex-version") => {
            let view = state.runtime_settings.codex_client_version_config().view();
            http::json(StatusCode::OK, &view)
        }
        (Method::PUT, "/api/v1/codex-version") => {
            let (_, patch, _) =
                match http::read_json_limited::<CodexClientVersionPatch>(req, 16 * 1024).await {
                    Ok(v) => v,
                    Err(resp) => return *resp,
                };
            let mut next = state.runtime_settings.codex_client_version_config();
            if let Err(err) = next.apply_patch(patch) {
                return http::json_error(StatusCode::BAD_REQUEST, err);
            }
            if let Err(err) = state
                .runtime_settings
                .save_codex_client_version(&state.db, next.clone(), util::now_ms())
                .await
            {
                return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, err);
            }
            http::json(StatusCode::OK, &next.view())
        }
        (Method::POST, "/api/v1/codex-version/sync") => match sync_now(&state).await {
            Ok(view) => http::json(StatusCode::OK, &view),
            Err(err) => {
                let view = state.runtime_settings.codex_client_version_config().view();
                http::json(
                    StatusCode::BAD_GATEWAY,
                    &json!({
                        "error": { "message": err, "type": "codex_version_sync_failed" },
                        "status": view
                    }),
                )
            }
        },
        _ => http::json_error(StatusCode::NOT_FOUND, "not found"),
    }
}

pub fn load_persisted_config(value: &Value) -> Result<CodexClientVersionConfig, String> {
    let config: CodexClientVersionConfig =
        serde_json::from_value(value.clone()).map_err(|err| err.to_string())?;
    config.validate()?;
    config.normalized()
}

pub fn apply_admin_setting_value(
    current: &mut CodexClientVersionConfig,
    value: &Value,
) -> Result<(), String> {
    let patch: CodexClientVersionPatch =
        serde_json::from_value(value.clone()).map_err(|err| err.to_string())?;
    current.apply_patch(patch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn normalize_version_accepts_valid_and_rejects_malformed() {
        assert_eq!(normalize_version("0.177.3").as_deref(), Some("0.177.3"));
        assert_eq!(
            normalize_version(" 0.178.0-alpha.4 ").as_deref(),
            Some("0.178.0-alpha.4")
        );
        assert_eq!(normalize_version("1.2").as_deref(), Some("1.2"));
        assert_eq!(normalize_version("1.2.3.4").as_deref(), Some("1.2.3.4"));

        for invalid in [
            "",
            "   ",
            "0",
            "0..1",
            "0.177.3-",
            "v0.177.3",
            "0.177.3 (Linux)",
            "0.177.3\r\nX-Injected: 1",
            "1.2.3.4.5",
        ] {
            assert_eq!(normalize_version(invalid), None, "invalid={invalid:?}");
        }
    }

    #[test]
    fn compare_versions_uses_numeric_semver_ordering() {
        assert_eq!(compare_versions("0.177.3", "0.99.0"), Ordering::Greater);
        assert_eq!(compare_versions("0.177.3", "0.177.1"), Ordering::Greater);
        assert_eq!(compare_versions("0.177.0", "0.177"), Ordering::Equal);
        assert_eq!(
            compare_versions("0.177.3", "0.177.3-alpha.1"),
            Ordering::Greater
        );
        assert_eq!(
            compare_versions("0.177.3-alpha.10", "0.177.3-alpha.2"),
            Ordering::Greater
        );
    }

    #[test]
    fn extract_stable_release_filters_prefix_draft_and_prerelease() {
        let releases = vec![
            GitHubRelease {
                tag_name: "rusty-v8-0.999.0".into(),
                draft: false,
                prerelease: false,
            },
            GitHubRelease {
                tag_name: "rust-v0.179.0-alpha.1".into(),
                draft: false,
                prerelease: false,
            },
            GitHubRelease {
                tag_name: "rust-v0.178.0".into(),
                draft: true,
                prerelease: false,
            },
            GitHubRelease {
                tag_name: "rust-v0.178.1".into(),
                draft: false,
                prerelease: true,
            },
            GitHubRelease {
                tag_name: "rust-v0.177.1".into(),
                draft: false,
                prerelease: false,
            },
            GitHubRelease {
                tag_name: "rust-v0.177.3".into(),
                draft: false,
                prerelease: false,
            },
        ];
        assert_eq!(
            extract_stable_release_version(&releases).as_deref(),
            Some("0.177.3")
        );
    }

    #[test]
    fn config_effective_version_precedence_manual_over_synced_over_builtin() {
        let mut cfg = CodexClientVersionConfig::default();
        assert_eq!(
            cfg.effective_version_with_source(),
            (FALLBACK_CLIENT_VERSION.to_string(), "builtin")
        );

        // Stale synced version below compiled fallback does not downgrade effective version.
        cfg.synced_version = Some("0.166.0".into());
        assert_eq!(
            cfg.effective_version_with_source(),
            (FALLBACK_CLIENT_VERSION.to_string(), "builtin")
        );

        // Newer synced version wins over builtin fallback.
        cfg.synced_version = Some("0.180.0".into());
        assert_eq!(
            cfg.effective_version_with_source(),
            ("0.180.0".to_string(), "synced")
        );

        // Manual version always takes precedence, even if pinned explicitly.
        cfg.manual_version = Some("0.177.1".into());
        assert_eq!(
            cfg.effective_version_with_source(),
            ("0.177.1".to_string(), "manual")
        );

        // Clearing manual version restores synced version without losing sync metadata.
        cfg.apply_patch(CodexClientVersionPatch {
            auto_sync: None,
            manual_version: Some(Some("   ".into())),
        })
        .expect("clear manual");
        assert_eq!(cfg.manual_version, None);
        assert_eq!(
            cfg.effective_version_with_source(),
            ("0.180.0".to_string(), "synced")
        );
    }

    #[test]
    fn sync_due_respects_auto_sync_interval_and_error_retry() {
        let now = 100_000_000_i64;
        let mut cfg = CodexClientVersionConfig::default();
        assert!(is_sync_due(&cfg, now));

        cfg.auto_sync = false;
        assert!(!is_sync_due(&cfg, now));

        cfg.auto_sync = true;
        cfg.synced_at_ms = Some(now - 60_000);
        cfg.last_attempt_at_ms = Some(now - 60_000);
        assert!(!is_sync_due(&cfg, now));
        assert!(is_sync_due(&cfg, now + SYNC_INTERVAL_MS));

        cfg.last_error = Some("timeout".into());
        assert!(!is_sync_due(&cfg, now));
        assert!(is_sync_due(&cfg, now + FAILED_RETRY_INTERVAL_MS));
    }

    #[tokio::test]
    async fn fetch_latest_falls_back_to_releases_list_when_latest_is_unrelated_tag() {
        let client =
            crate::upstream::new_upstream_client(Duration::from_secs(2), Duration::from_secs(2), 2)
                .expect("client");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let worker = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().expect("accept");
                let mut buf = [0_u8; 2048];
                let n = socket.read(&mut buf).expect("read");
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.starts_with("GET /latest ") {
                    r#"{"tag_name":"rusty-v8-0.999.0","draft":false,"prerelease":false}"#
                } else {
                    r#"[
                        {"tag_name":"rust-v0.181.0-alpha.1","draft":false,"prerelease":true},
                        {"tag_name":"rust-v0.180.2","draft":false,"prerelease":false},
                        {"tag_name":"rust-v0.177.3","draft":false,"prerelease":false}
                    ]"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                socket.write_all(resp.as_bytes()).expect("write");
            }
        });

        let version = fetch_latest_stable_version_from(
            &client,
            &format!("http://{addr}/latest"),
            &format!("http://{addr}/list"),
            Duration::from_secs(2),
            None,
        )
        .await
        .expect("synced version");
        worker.join().expect("worker");
        assert_eq!(version, "0.180.2");
    }
}
