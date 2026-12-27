use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::{CliError, CliResult};

pub const DEFAULT_PROFILE: &str = "default";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileCredentials {
    pub gateway_url: String,
    pub api_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CredentialsStore {
    #[serde(default = "default_profile_name")]
    pub active_profile: String,
    #[serde(default)]
    pub profiles: BTreeMap<String, ProfileCredentials>,
}

fn default_profile_name() -> String {
    DEFAULT_PROFILE.to_string()
}

#[derive(Clone, Debug)]
pub struct ResolvedAuth {
    pub profile_name: String,
    pub gateway_url: String,
    pub api_key: String,
    pub key_name: Option<String>,
    pub from_env: bool,
}

pub fn normalize_gateway_url(raw: &str) -> CliResult<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(CliError::new("gateway URL cannot be empty"));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|err| CliError::new(format!("invalid gateway URL '{trimmed}': {err}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(CliError::new(format!(
            "gateway URL must use http:// or https:// (got '{trimmed}')"
        )));
    }
    if parsed.host_str().is_none() {
        return Err(CliError::new(format!(
            "gateway URL is missing host: '{trimmed}'"
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CliError::new(
            "gateway URL must not embed basic auth credentials",
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(CliError::new(
            "gateway URL must not include query string or fragment",
        ));
    }
    Ok(trimmed.to_string())
}

pub fn config_dir() -> CliResult<PathBuf> {
    if let Ok(override_dir) = std::env::var("FARO_CONFIG_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    let base = dirs::config_dir()
        .ok_or_else(|| CliError::new("unable to locate user config directory"))?;
    Ok(base.join("faro"))
}

pub fn read_preferences(agent: &str) -> CliResult<Vec<String>> {
    let path = config_dir()?.join(format!("{agent}-models.json"));
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err.into()),
    }
}

pub fn preferences(agent: &str, models: Vec<String>, reset: bool) -> CliResult<()> {
    let path = config_dir()?.join(format!("{agent}-models.json"));
    if reset {
        if path.try_exists()? {
            fs::remove_file(&path)?;
        }
    } else if !models.is_empty() {
        let mut names = Vec::new();
        for model in &models {
            let name = model.trim();
            if name.is_empty() {
                return Err(CliError::new("empty model ID"));
            }
            if !names.contains(&name) {
                names.push(name);
            }
        }
        atomic_write_file(&path, &serde_json::to_vec_pretty(&names)?)?;
    }
    let saved = read_preferences(agent)?;
    if saved.is_empty() {
        println!("{agent} picker: all visible models authorized by the gateway");
    } else {
        println!("{agent} picker preference (local only):");
        for (index, id) in saved.iter().enumerate() {
            println!("  {}. {id}", index + 1);
        }
    }
    if reset || !models.is_empty() {
        println!(
            "Applies on the next `faro {agent}`. Re-run `faro setup {agent}` to refresh persistent setup."
        );
    }
    Ok(())
}

pub fn gateway_root(gateway_url: &str) -> &str {
    let base = gateway_url.trim().trim_end_matches('/');
    base.strip_suffix("/v1")
        .unwrap_or(base)
        .trim_end_matches('/')
}

pub fn credentials_path() -> CliResult<PathBuf> {
    Ok(config_dir()?.join("credentials.json"))
}

pub fn load_store() -> CliResult<CredentialsStore> {
    let path = credentials_path()?;
    load_store_from(&path)
}

pub fn load_store_from(path: &Path) -> CliResult<CredentialsStore> {
    if !path.exists() {
        return Ok(CredentialsStore {
            active_profile: DEFAULT_PROFILE.to_string(),
            profiles: BTreeMap::new(),
        });
    }
    let raw = fs::read_to_string(path).map_err(|err| {
        CliError::new(format!(
            "failed to read credentials file {}: {err}",
            path.display()
        ))
    })?;
    let mut store: CredentialsStore = serde_json::from_str(&raw).map_err(|err| {
        CliError::new(format!(
            "invalid credentials file {}: {err}",
            path.display()
        ))
    })?;
    if store.active_profile.trim().is_empty() {
        store.active_profile = DEFAULT_PROFILE.to_string();
    }
    Ok(store)
}

pub fn save_store(store: &CredentialsStore) -> CliResult<PathBuf> {
    let path = credentials_path()?;
    save_store_to(&path, store)?;
    Ok(path)
}

pub fn save_store_to(path: &Path, store: &CredentialsStore) -> CliResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        restrict_dir_permissions(parent);
    }
    let serialized = serde_json::to_string_pretty(store)?;
    atomic_write_file(path, serialized.as_bytes())
}

pub(crate) fn atomic_write_file(path: &Path, contents: &[u8]) -> CliResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let tmp_path = path.with_file_name(format!("{file_name}.faro-tmp.{}", std::process::id()));
    write_restricted_file(&tmp_path, contents)?;
    fs::rename(&tmp_path, path).map_err(|err| {
        let _ = fs::remove_file(&tmp_path);
        CliError::new(format!("failed to write {}: {err}", path.display()))
    })?;
    Ok(())
}

pub fn write_restricted_file(path: &Path, contents: &[u8]) -> CliResult<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;

        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(contents)?;
        file.sync_all()?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::write(path, contents)?;
        Ok(())
    }
}

pub fn restrict_dir_permissions(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
}

/// Resolves active credentials from explicit CLI/env overrides first, then stored profile.
/// Security invariant: NEVER reads `gateway_url` from project/repository working directories.
pub fn resolve_auth(
    profile_override: Option<&str>,
    gateway_override: Option<&str>,
) -> CliResult<ResolvedAuth> {
    let env_gateway = gateway_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            std::env::var("FARO_GATEWAY_URL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });
    let env_key = std::env::var("FARO_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if let (Some(gw), Some(key)) = (&env_gateway, &env_key) {
        return Ok(ResolvedAuth {
            profile_name: profile_override.unwrap_or("env").trim().to_string(),
            gateway_url: normalize_gateway_url(gw)?,
            api_key: key.clone(),
            key_name: None,
            from_env: true,
        });
    }

    let store = load_store()?;
    let target_profile = profile_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            std::env::var("FARO_PROFILE")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| store.active_profile.clone());

    let Some(entry) = store.profiles.get(&target_profile) else {
        return Err(CliError::new(format!(
            "not signed in to Faro (profile '{target_profile}' not found). Run `faro login <gateway-url>` first."
        )));
    };

    let gateway_url = match env_gateway {
        Some(gw) => normalize_gateway_url(&gw)?,
        None => normalize_gateway_url(&entry.gateway_url)?,
    };
    let api_key = env_key.unwrap_or_else(|| entry.api_key.clone());

    Ok(ResolvedAuth {
        profile_name: target_profile,
        gateway_url,
        api_key,
        key_name: entry.key_name.clone(),
        from_env: false,
    })
}

pub fn mask_secret(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    if chars.len() <= 8 {
        return "••••".to_string();
    }
    let head: String = chars.iter().take(4).collect();
    let tail: String = chars.iter().skip(chars.len() - 4).collect();
    format!("{head}••••{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_valid_gateway_urls_and_rejects_unsafe_ones() {
        assert_eq!(
            normalize_gateway_url("https://faro.example.com/").unwrap(),
            "https://faro.example.com"
        );
        assert_eq!(
            normalize_gateway_url("http://127.0.0.1:8080///").unwrap(),
            "http://127.0.0.1:8080"
        );
        assert!(normalize_gateway_url("ftp://example.com").is_err());
        assert!(normalize_gateway_url("https://user:pass@example.com").is_err());
        assert!(normalize_gateway_url("https://example.com?foo=bar").is_err());
    }

    #[test]
    fn round_trips_credentials_store() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("credentials.json");
        let mut store = CredentialsStore {
            active_profile: "work".to_string(),
            ..Default::default()
        };
        store.profiles.insert(
            "work".to_string(),
            ProfileCredentials {
                gateway_url: "https://gate.example.com".to_string(),
                api_key: "cg_secret_123456".to_string(),
                key_id: Some(7),
                key_name: Some("cli-laptop".to_string()),
                expires_at_ms: None,
            },
        );
        save_store_to(&file, &store).unwrap();
        let loaded = load_store_from(&file).unwrap();
        assert_eq!(loaded.active_profile, "work");
        assert_eq!(loaded.profiles["work"].api_key, "cg_secret_123456");
        assert_eq!(mask_secret("cg_secret_123456"), "cg_s••••3456");
    }
}
