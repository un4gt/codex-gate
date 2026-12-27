use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use toml_edit::{Array, DocumentMut, Item, Table, value};

use crate::adapters::{claude, droid, dsh, pi_family};
use crate::client::{BootstrapInfo, FaroClient};
use crate::config::{
    atomic_write_file, config_dir, resolve_auth, restrict_dir_permissions, write_restricted_file,
};
use crate::error::{CliError, CliResult};

pub const SUPPORTED_SETUP_TARGETS: &[&str] = &["codex", "claude", "pi", "droid", "dsh"];
const DSH_MANAGED_START: &str =
    "# >>> faro managed block (managed by `faro setup dsh`; restore with `faro reset dsh`) >>>";
const DSH_MANAGED_END: &str = "# <<< faro managed block <<<";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetupReceipt {
    pub target: String,
    pub config_path: PathBuf,
    pub existed_before: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<PathBuf>,
    pub created_at_ms: i64,
}

pub struct SetupApplyInput<'a> {
    pub target: &'a str,
    pub config_path: &'a Path,
    pub receipts_dir: &'a Path,
    pub gateway_url: &'a str,
    pub faro_exe: &'a str,
    pub profile_arg: Option<&'a str>,
    pub bootstrap: Option<&'a BootstrapInfo>,
    pub codex_catalog: Option<&'a [u8]>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn receipts_dir() -> CliResult<PathBuf> {
    Ok(config_dir()?.join("receipts"))
}

fn current_faro_exe() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| "faro".to_string())
}

fn normalize_target(raw: &str) -> CliResult<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "codex" => Ok("codex"),
        "claude" => Ok("claude"),
        "pi" => Ok("pi"),
        "droid" => Ok("droid"),
        "dsh" => Ok("dsh"),
        other => Err(CliError::new(format!(
            "unsupported setup target '{other}'. Supported targets: {}",
            SUPPORTED_SETUP_TARGETS.join(", ")
        ))),
    }
}

pub fn resolve_target_config_path(target: &str) -> CliResult<PathBuf> {
    let normalized = normalize_target(target)?;
    match normalized {
        "codex" => {
            if let Ok(codex_home) = std::env::var("CODEX_HOME")
                && !codex_home.trim().is_empty()
            {
                return Ok(PathBuf::from(codex_home.trim()).join("config.toml"));
            }
            let home = dirs::home_dir()
                .ok_or_else(|| CliError::new("unable to locate user home directory"))?;
            Ok(home.join(".codex").join("config.toml"))
        }
        "claude" => {
            if let Ok(claude_dir) = std::env::var("CLAUDE_CONFIG_DIR")
                && !claude_dir.trim().is_empty()
            {
                return Ok(PathBuf::from(claude_dir.trim()).join("settings.json"));
            }
            let home = dirs::home_dir()
                .ok_or_else(|| CliError::new("unable to locate user home directory"))?;
            Ok(home.join(".claude").join("settings.json"))
        }
        "pi" => {
            if let Ok(pi_dir) = std::env::var("PI_CODING_AGENT_DIR")
                && !pi_dir.trim().is_empty()
            {
                return Ok(PathBuf::from(pi_dir.trim()).join("models.json"));
            }
            let home = dirs::home_dir()
                .ok_or_else(|| CliError::new("unable to locate user home directory"))?;
            Ok(home.join(".pi").join("agent").join("models.json"))
        }
        "droid" => {
            if let Ok(factory_dir) = std::env::var("FACTORY_CONFIG_DIR")
                && !factory_dir.trim().is_empty()
            {
                return Ok(PathBuf::from(factory_dir.trim()).join("settings.json"));
            }
            let home = dirs::home_dir()
                .ok_or_else(|| CliError::new("unable to locate user home directory"))?;
            Ok(home.join(".factory").join("settings.json"))
        }
        "dsh" => {
            if let Ok(dsh_home) = std::env::var("DSH_HOME")
                && !dsh_home.trim().is_empty()
            {
                return Ok(PathBuf::from(dsh_home.trim()).join("cordis.patch.yml"));
            }
            let home = dirs::home_dir()
                .ok_or_else(|| CliError::new("unable to locate user home directory"))?;
            Ok(home.join(".dsh").join("cordis.patch.yml"))
        }
        _ => unreachable!(),
    }
}

fn receipt_path(receipts_dir: &Path, target: &str) -> PathBuf {
    receipts_dir.join(format!("{target}.json"))
}

fn backup_file_path(receipts_dir: &Path, target: &str) -> PathBuf {
    receipts_dir.join(format!("{target}.backup"))
}

fn shell_quote_arg(exe: &str) -> String {
    if exe
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_.-/:".contains(c))
    {
        return exe.to_string();
    }
    if cfg!(windows)
        || exe
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " _.-/:\\\t".contains(c))
    {
        let escaped = exe.replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        // POSIX command substitution still runs inside double quotes.
        format!("'{}'", exe.replace('\'', "'\\''"))
    }
}

fn token_helper_shell_cmd(faro_exe: &str, profile_arg: Option<&str>) -> String {
    let exe = shell_quote_arg(faro_exe);
    match profile_arg {
        Some(profile) if !profile.is_empty() => {
            format!("{exe} --profile {} auth token", shell_quote_arg(profile))
        }
        _ => format!("{exe} auth token"),
    }
}

fn gateway_root_and_v1(gateway_url: &str) -> (String, String) {
    let root = crate::config::gateway_root(gateway_url);
    (root.to_string(), format!("{root}/v1"))
}

fn patch_codex_config(
    existing: Option<&str>,
    gateway_url: &str,
    faro_exe: &str,
    profile_arg: Option<&str>,
    catalog: Option<&Path>,
) -> CliResult<String> {
    let mut doc = match existing {
        Some(raw) => DocumentMut::from_str(raw).map_err(|err| {
            CliError::new(format!("existing Codex config.toml is invalid: {err}"))
        })?,
        None => DocumentMut::new(),
    };

    let (_, base_v1) = gateway_root_and_v1(gateway_url);
    let catalog_url = format!("{base_v1}/models");

    doc["model_provider"] = value("faro");
    if crate::codex_catalog::has_invalid_astra_effort(&doc, None) {
        doc.remove("model_reasoning_effort");
    }
    if let Some(path) = catalog {
        doc["model_catalog_json"] = value(path.to_string_lossy().as_ref());
    } else {
        doc.remove("model_catalog_json");
    }

    if !doc.as_table().contains_key("model_providers") || !doc["model_providers"].is_table() {
        let mut providers = Table::new();
        providers.set_implicit(true);
        doc["model_providers"] = Item::Table(providers);
    }

    let providers_table = doc["model_providers"]
        .as_table_mut()
        .ok_or_else(|| CliError::new("unable to update [model_providers] in config.toml"))?;

    let mut faro_table = providers_table
        .get("faro")
        .and_then(Item::as_table)
        .cloned()
        .unwrap_or_default();
    faro_table["name"] = value("Faro");
    faro_table["base_url"] = value(base_v1);
    faro_table["model_catalog_url"] = value(catalog_url);
    faro_table["wire_api"] = value("responses");
    faro_table["supports_websockets"] = value(true);
    // Codex rejects providers that combine a credential helper with an environment key.
    faro_table.remove("env_key");

    let mut auth_table = Table::new();
    auth_table["command"] = value(faro_exe);
    let mut args_arr = Array::new();
    if let Some(profile) = profile_arg.filter(|p| !p.is_empty()) {
        args_arr.push("--profile");
        args_arr.push(profile);
    }
    args_arr.push("auth");
    args_arr.push("token");
    auth_table["args"] = value(args_arr);
    faro_table["auth"] = Item::Table(auth_table);

    providers_table["faro"] = Item::Table(faro_table);

    if !doc.as_table().contains_key("features") || !doc["features"].is_table() {
        doc["features"] = Item::Table(Table::new());
    }
    if let Some(features) = doc["features"].as_table_mut() {
        features["api_key_model_discovery"] = value(true);
    }

    Ok(doc.to_string())
}

fn patch_claude_settings(
    existing: Option<&str>,
    gateway_url: &str,
    faro_exe: &str,
    profile_arg: Option<&str>,
    bootstrap: Option<&BootstrapInfo>,
) -> CliResult<String> {
    let mut root: Value = match existing {
        Some(raw) if !raw.trim().is_empty() => serde_json::from_str(raw).map_err(|err| {
            CliError::new(format!(
                "existing Claude settings.json is invalid JSON: {err}"
            ))
        })?,
        _ => json!({}),
    };

    let obj = root.as_object_mut().ok_or_else(|| {
        CliError::new("existing Claude settings.json root value must be a JSON object")
    })?;

    let (gw_root, _) = gateway_root_and_v1(gateway_url);
    obj.insert(
        "apiKeyHelper".to_string(),
        Value::String(token_helper_shell_cmd(faro_exe, profile_arg)),
    );

    let selected = claude::apply_picker(obj, bootstrap, None)?;
    let env_entry = obj
        .entry("env".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !env_entry.is_object() {
        *env_entry = Value::Object(Map::new());
    }
    if let Some(env_map) = env_entry.as_object_mut() {
        for key in [
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            "CLAUDE_CODE_USE_FOUNDRY",
        ] {
            env_map.remove(key);
        }
        env_map.insert("ANTHROPIC_BASE_URL".to_string(), Value::String(gw_root));
        env_map.insert(
            "ANTHROPIC_API_KEY".to_string(),
            Value::String(String::new()),
        );
        env_map.insert(
            "CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY".to_string(),
            json!(if selected.is_some() { "0" } else { "1" }),
        );
        env_map.insert(
            "CLAUDE_CODE_SKIP_FAST_MODE_ORG_CHECK".to_string(),
            Value::String("1".to_string()),
        );
        env_map.insert(
            "ENABLE_TOOL_SEARCH".to_string(),
            Value::String("false".to_string()),
        );
    }

    Ok(serde_json::to_string_pretty(&root)? + "\n")
}

fn patch_pi_models(
    existing: Option<&str>,
    gateway_url: &str,
    faro_exe: &str,
    profile_arg: Option<&str>,
    bootstrap: Option<&BootstrapInfo>,
) -> CliResult<String> {
    let mut root: Value = match existing {
        Some(raw) if !raw.trim().is_empty() => serde_json::from_str(raw).map_err(|err| {
            CliError::new(format!("existing Pi models.json is invalid JSON: {err}"))
        })?,
        _ => json!({}),
    };

    let obj = root
        .as_object_mut()
        .ok_or_else(|| CliError::new("existing Pi models.json root value must be a JSON object"))?;

    let routes = pi_family::pi_routes(bootstrap, None)?;
    // Pi runs credential helpers through a shell that consumes unquoted Windows backslashes.
    let pi_exe = if cfg!(windows) {
        faro_exe.replace('\\', "/")
    } else {
        faro_exe.to_string()
    };
    let key = format!("!{}", token_helper_shell_cmd(&pi_exe, profile_arg));
    let provider = pi_family::pi_provider(gateway_url, &routes, &key);
    let providers_entry = obj
        .entry("providers".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !providers_entry.is_object() {
        *providers_entry = Value::Object(Map::new());
    }
    if let Some(providers_map) = providers_entry.as_object_mut() {
        providers_map.insert("faro".to_string(), provider);
    }

    Ok(serde_json::to_string_pretty(&root)? + "\n")
}

fn patch_droid_settings(
    existing: Option<&str>,
    gateway_url: &str,
    bootstrap: Option<&BootstrapInfo>,
    helper: &str,
) -> CliResult<String> {
    let parsed: Option<Value> = match existing {
        Some(raw) if !raw.trim().is_empty() => {
            let val: Value = serde_json::from_str(raw).map_err(|err| {
                CliError::new(format!(
                    "existing Factory settings.json is invalid JSON: {err}"
                ))
            })?;
            if !val.is_object() {
                return Err(CliError::new(
                    "existing Factory settings.json root value must be a JSON object",
                ));
            }
            Some(val)
        }
        _ => None,
    };

    let faro_models = droid::build_droid_custom_models(gateway_url, None, bootstrap, Some(helper))?;
    let merged = droid::merge_droid_settings_object(parsed, faro_models, false);
    Ok(serde_json::to_string_pretty(&merged)? + "\n")
}

fn patch_dsh_cordis_patch(
    existing: Option<&str>,
    gateway_url: &str,
    bootstrap: Option<&BootstrapInfo>,
) -> CliResult<String> {
    let row = dsh::render_dsh_provider_patch_yaml(gateway_url, None, bootstrap)?;
    let block = format!("{DSH_MANAGED_START}\n{row}{DSH_MANAGED_END}\n");

    let Some(raw) = existing else {
        return Ok(block);
    };
    if raw.trim().is_empty() {
        return Ok(block);
    }

    if let Some(start_idx) = raw.find(DSH_MANAGED_START)
        && let Some(rel_end) = raw[start_idx..].find(DSH_MANAGED_END)
    {
        let end_idx = start_idx + rel_end + DSH_MANAGED_END.len();
        let after = raw[end_idx..].trim_start_matches(['\r', '\n']);
        let before = raw[..start_idx].trim_end_matches(['\r', '\n']);
        let mut out = String::new();
        if !before.is_empty() {
            out.push_str(before);
            out.push_str("\n\n");
        }
        out.push_str(&block);
        if !after.is_empty() {
            out.push('\n');
            out.push_str(after);
            if !after.ends_with('\n') {
                out.push('\n');
            }
        }
        return Ok(out);
    }

    let mut out = raw.trim_end_matches(['\r', '\n']).to_string();
    out.push_str("\n\n");
    out.push_str(&block);
    Ok(out)
}

pub fn apply_setup_to_path(input: &SetupApplyInput<'_>) -> CliResult<SetupReceipt> {
    let target = normalize_target(input.target)?;
    fs::create_dir_all(input.receipts_dir)?;
    restrict_dir_permissions(input.receipts_dir);

    // Validate the model selection and settings before creating any receipt or backup.
    let existing_text = if input.config_path.try_exists()? {
        Some(fs::read_to_string(input.config_path)?)
    } else {
        None
    };

    let catalog_path = input.receipts_dir.join("codex-catalog.json");
    let updated = match target {
        "codex" => patch_codex_config(
            existing_text.as_deref(),
            input.gateway_url,
            input.faro_exe,
            input.profile_arg,
            input.codex_catalog.map(|_| catalog_path.as_path()),
        )?,
        "claude" => patch_claude_settings(
            existing_text.as_deref(),
            input.gateway_url,
            input.faro_exe,
            input.profile_arg,
            input.bootstrap,
        )?,
        "pi" => patch_pi_models(
            existing_text.as_deref(),
            input.gateway_url,
            input.faro_exe,
            input.profile_arg,
            input.bootstrap,
        )?,
        "droid" => patch_droid_settings(
            existing_text.as_deref(),
            input.gateway_url,
            input.bootstrap,
            &token_helper_shell_cmd(input.faro_exe, input.profile_arg),
        )?,
        "dsh" => {
            patch_dsh_cordis_patch(existing_text.as_deref(), input.gateway_url, input.bootstrap)?
        }
        _ => unreachable!(),
    };

    let r_path = receipt_path(input.receipts_dir, target);
    let receipt = if r_path.exists() {
        let raw = fs::read_to_string(&r_path)?;
        let existing: SetupReceipt = serde_json::from_str(&raw).map_err(|err| {
            CliError::new(format!(
                "corrupted setup receipt {}: {err}",
                r_path.display()
            ))
        })?;
        if existing.config_path != input.config_path {
            return Err(CliError::new(format!(
                "an active Faro setup receipt for '{target}' already tracks {}. Run `faro reset {target}` before applying to {}.",
                existing.config_path.display(),
                input.config_path.display()
            )));
        }
        existing
    } else {
        let existed_before = existing_text.is_some();
        let backup_path = if let Some(original) = &existing_text {
            let b_path = backup_file_path(input.receipts_dir, target);
            write_restricted_file(&b_path, original.as_bytes())?;
            Some(b_path)
        } else {
            None
        };
        let created = SetupReceipt {
            target: target.to_string(),
            config_path: input.config_path.to_path_buf(),
            existed_before,
            backup_path,
            created_at_ms: now_ms(),
        };
        let serialized = serde_json::to_string_pretty(&created)?;
        write_restricted_file(&r_path, serialized.as_bytes())?;
        created
    };

    if let Some(catalog) = input.codex_catalog {
        atomic_write_file(&catalog_path, catalog)?;
    }
    atomic_write_file(input.config_path, updated.as_bytes())?;
    if target == "codex" && input.codex_catalog.is_none() && catalog_path.try_exists()? {
        fs::remove_file(catalog_path)?;
    }
    Ok(receipt)
}

pub fn reset_from_receipts_dir(receipts_dir: &Path, target: &str) -> CliResult<SetupReceipt> {
    let target = normalize_target(target)?;
    let r_path = receipt_path(receipts_dir, target);
    if !r_path.exists() {
        return Err(CliError::new(format!(
            "no active Faro setup receipt found for '{target}'."
        )));
    }
    let raw = fs::read_to_string(&r_path)?;
    let receipt: SetupReceipt = serde_json::from_str(&raw).map_err(|err| {
        CliError::new(format!(
            "corrupted setup receipt {}: {err}",
            r_path.display()
        ))
    })?;

    if receipt.existed_before {
        let backup = receipt.backup_path.as_ref().ok_or_else(|| {
            CliError::new(format!(
                "setup receipt for '{target}' is missing backup_path; cannot restore"
            ))
        })?;
        let original_bytes = fs::read(backup).map_err(|err| {
            CliError::new(format!(
                "failed to read backup file {}: {err}",
                backup.display()
            ))
        })?;
        atomic_write_file(&receipt.config_path, &original_bytes)?;
        let _ = fs::remove_file(backup);
    } else if receipt.config_path.exists() {
        fs::remove_file(&receipt.config_path)?;
    }

    if target == "codex" {
        let catalog = receipts_dir.join("codex-catalog.json");
        if catalog.try_exists()? {
            fs::remove_file(catalog)?;
        }
    }
    fs::remove_file(&r_path)?;
    Ok(receipt)
}

pub fn run_setup_list() -> CliResult<()> {
    let r_dir = receipts_dir()?;
    println!("{:<10}  {:<12}  CONFIG PATH", "TARGET", "STATE");
    for target in SUPPORTED_SETUP_TARGETS {
        let r_path = receipt_path(&r_dir, target);
        if r_path.exists()
            && let Ok(raw) = fs::read_to_string(&r_path)
            && let Ok(receipt) = serde_json::from_str::<SetupReceipt>(&raw)
        {
            println!(
                "{:<10}  {:<12}  {}",
                target,
                "configured",
                receipt.config_path.display()
            );
            continue;
        }
        let default_path = resolve_target_config_path(target)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "(unknown)".to_string());
        println!("{:<10}  {:<12}  {}", target, "unmanaged", default_path);
    }
    Ok(())
}

pub fn run_setup(
    target: &str,
    profile: Option<&str>,
    gateway: Option<&str>,
    offline: bool,
) -> CliResult<()> {
    if target.eq_ignore_ascii_case("list") {
        return run_setup_list();
    }
    let normalized = normalize_target(target)?;
    let auth = resolve_auth(profile, gateway)?;
    let config_path = resolve_target_config_path(normalized)?;
    let r_dir = receipts_dir()?;
    let faro_exe = current_faro_exe();

    let bootstrap = if !offline {
        let client = FaroClient::new(5);
        match client.fetch_bootstrap(&auth.gateway_url, &auth.api_key) {
            Ok((info, _)) => Some(info),
            Err(err) if err.message.contains("HTTP 401") || err.message.contains("HTTP 403") => {
                return Err(err);
            }
            Err(err) => {
                eprintln!(
                    "Warning: could not fetch gateway catalog ({}); writing fallback model list.",
                    err.message
                );
                None
            }
        }
    } else {
        None
    };

    let codex_catalog = if normalized == "codex"
        && let Some(info) = bootstrap.as_ref()
    {
        let (_, base_v1) = gateway_root_and_v1(&auth.gateway_url);
        let program = crate::runner::find_executable_optional(&["codex"]);
        crate::codex_catalog::prepare(&base_v1, &auth.api_key, info, program.as_deref())?
    } else {
        None
    };
    let profile_arg = if auth.from_env {
        None
    } else {
        Some(auth.profile_name.as_str())
    };

    let receipt = apply_setup_to_path(&SetupApplyInput {
        target: normalized,
        config_path: &config_path,
        receipts_dir: &r_dir,
        gateway_url: &auth.gateway_url,
        faro_exe: &faro_exe,
        profile_arg,
        bootstrap: bootstrap.as_ref(),
        codex_catalog: codex_catalog.as_deref(),
    })?;

    println!(
        "Configured {normalized} to route through Faro ({}).",
        auth.gateway_url
    );
    println!("  Config:  {}", receipt.config_path.display());
    if let Some(backup) = &receipt.backup_path {
        println!("  Backup:  {} (preserved byte-for-byte)", backup.display());
    } else {
        println!(
            "  Backup:  none (file did not exist before; `faro reset {normalized}` will remove it)"
        );
    }
    println!("  Restore: faro reset {normalized}");
    if normalized == "dsh" {
        println!(
            "  Note:    No raw API key was written to disk. Export `FARO_API_KEY` (e.g. `export FARO_API_KEY=\"$(faro auth token)\"`) or launch via `faro {normalized}`."
        );
    }
    Ok(())
}

pub fn run_reset(target: &str) -> CliResult<()> {
    let normalized = normalize_target(target)?;
    let r_dir = receipts_dir()?;
    let receipt = reset_from_receipts_dir(&r_dir, normalized)?;
    if receipt.existed_before {
        println!(
            "Restored {} byte-for-byte from backup.",
            receipt.config_path.display()
        );
    } else {
        println!(
            "Removed Faro-created config {} cleanly.",
            receipt.config_path.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{BootstrapEndpoints, BootstrapKeyInfo, BootstrapModel};

    #[test]
    fn setup_and_reset_codex_restores_exact_bytes_even_after_reapply() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("codex").join("config.toml");
        let receipts_dir = dir.path().join("receipts");
        fs::create_dir_all(config_path.parent().unwrap()).unwrap();

        let original = br#"# user comment preserved
model = "gpt-6.3-astra"
model_reasoning_effort = "none"
[model_providers.custom]
name = "Custom"
[model_providers.faro]
env_key = "FARO_API_KEY"
[model_providers.faro.auth]
command = "faro"
"#;
        fs::write(&config_path, original).unwrap();

        let input = SetupApplyInput {
            target: "codex",
            config_path: &config_path,
            receipts_dir: &receipts_dir,
            gateway_url: "https://faro.example.com",
            faro_exe: "/usr/local/bin/faro",
            profile_arg: None,
            codex_catalog: Some(br#"{"models":[]}"#),
            bootstrap: None,
        };
        apply_setup_to_path(&input).unwrap();
        let patched = fs::read_to_string(&config_path).unwrap();
        assert!(patched.contains("# user comment preserved"));
        assert!(patched.contains("model_provider = \"faro\""));
        assert!(patched.contains("base_url = \"https://faro.example.com/v1\""));
        assert!(patched.contains("api_key_model_discovery = true"));
        assert!(patched.contains("command = \"/usr/local/bin/faro\""));
        let config = patched.parse::<DocumentMut>().unwrap();
        assert!(config["model_providers"]["faro"].get("env_key").is_none());
        assert!(config.get("model_reasoning_effort").is_none());
        let catalog = Path::new(config["model_catalog_json"].as_str().unwrap());
        assert_eq!(fs::read(catalog).unwrap(), input.codex_catalog.unwrap());

        // Re-applying setup with a new gateway must NOT overwrite the original pre-Faro backup!
        let input2 = SetupApplyInput {
            gateway_url: "https://faro2.example.com",
            ..input
        };
        apply_setup_to_path(&input2).unwrap();
        let patched2 = fs::read_to_string(&config_path).unwrap();
        assert!(patched2.contains("base_url = \"https://faro2.example.com/v1\""));

        // Reset restores original bytes exactly.
        reset_from_receipts_dir(&receipts_dir, "codex").unwrap();
        let restored = fs::read(&config_path).unwrap();
        assert_eq!(restored, original);
        assert!(!catalog.exists());
        assert!(!receipt_path(&receipts_dir, "codex").exists());
    }

    #[test]
    fn setup_and_reset_claude_handles_existing_and_new_files_without_plaintext_secret() {
        let dir = tempfile::tempdir().unwrap();
        let receipts_dir = dir.path().join("receipts");

        // Case A: new file created -> deleted on reset
        let new_cfg = dir.path().join("claude-new").join("settings.json");
        apply_setup_to_path(&SetupApplyInput {
            target: "claude",
            config_path: &new_cfg,
            receipts_dir: &receipts_dir,
            gateway_url: "http://127.0.0.1:8080/v1",
            faro_exe: "C:\\Program Files\\Faro\\faro.exe",
            profile_arg: Some("work"),
            codex_catalog: None,
            bootstrap: None,
        })
        .unwrap();
        let text = fs::read_to_string(&new_cfg).unwrap();
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            parsed["apiKeyHelper"],
            "\"C:\\Program Files\\Faro\\faro.exe\" --profile work auth token"
        );
        assert_eq!(parsed["env"]["ANTHROPIC_BASE_URL"], "http://127.0.0.1:8080");
        assert_eq!(parsed["env"]["ANTHROPIC_API_KEY"], "");
        assert_eq!(
            parsed["env"]["CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY"],
            "1"
        );

        reset_from_receipts_dir(&receipts_dir, "claude").unwrap();
        assert!(!new_cfg.exists());

        // Case B: existing file preserves extra keys and restores byte-for-byte
        let existing_cfg = dir.path().join("claude-existing").join("settings.json");
        fs::create_dir_all(existing_cfg.parent().unwrap()).unwrap();
        let orig = b"{\n  \"theme\": \"dark\",\n  \"env\": { \"CUSTOM_FLAG\": \"yes\" }\n}\n";
        fs::write(&existing_cfg, orig).unwrap();
        apply_setup_to_path(&SetupApplyInput {
            target: "claude",
            config_path: &existing_cfg,
            receipts_dir: &receipts_dir,
            gateway_url: "http://127.0.0.1:8080",
            faro_exe: "/usr/local/bin/faro",
            profile_arg: None,
            codex_catalog: None,
            bootstrap: None,
        })
        .unwrap();
        let merged: Value =
            serde_json::from_str(&fs::read_to_string(&existing_cfg).unwrap()).unwrap();
        assert_eq!(merged["theme"], "dark");
        assert_eq!(merged["env"]["CUSTOM_FLAG"], "yes");

        reset_from_receipts_dir(&receipts_dir, "claude").unwrap();
        assert_eq!(fs::read(&existing_cfg).unwrap(), orig);
    }

    #[test]
    fn setup_and_reset_pi_merges_faro_provider() {
        let dir = tempfile::tempdir().unwrap();
        let models_path = dir.path().join("pi").join("models.json");
        let receipts_dir = dir.path().join("receipts");
        let info = BootstrapInfo {
            server_version: "0.0.67".to_string(),
            key: BootstrapKeyInfo {
                id: 1,
                name: "dev".to_string(),
                expires_at_ms: None,
                usage_limit: None,
                allowed_provider_count: 1,
            },
            endpoints: BootstrapEndpoints {
                openai: "/v1".to_string(),
                anthropic: String::new(),
                gemini: "/v1beta".to_string(),
            },
            models: vec![BootstrapModel {
                id: "gpt-5.4".to_string(),
                protocols: vec!["chat_completions".to_string(), "responses".to_string()],
                is_route_rule: false,
            }],
        };

        apply_setup_to_path(&SetupApplyInput {
            target: "pi",
            config_path: &models_path,
            receipts_dir: &receipts_dir,
            gateway_url: "http://127.0.0.1:8080",
            faro_exe: "/usr/local/bin/faro",
            profile_arg: None,
            codex_catalog: None,
            bootstrap: Some(&info),
        })
        .unwrap();

        let parsed: Value =
            serde_json::from_str(&fs::read_to_string(&models_path).unwrap()).unwrap();
        assert_eq!(
            parsed["providers"]["faro"]["baseUrl"],
            "http://127.0.0.1:8080/v1"
        );
        assert_eq!(
            parsed["providers"]["faro"]["apiKey"],
            "!/usr/local/bin/faro auth token"
        );
        assert_eq!(parsed["providers"]["faro"]["models"][0]["id"], "gpt-5.4");

        reset_from_receipts_dir(&receipts_dir, "pi").unwrap();
        assert!(!models_path.exists());
    }

    #[test]
    fn setup_and_reset_droid_and_dsh_preserve_user_content_and_restore_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        let receipts_dir = dir.path().join("receipts");

        // Droid: preserves user custom model + extra keys and restores exact bytes
        let droid_cfg = dir.path().join("factory").join("settings.json");
        fs::create_dir_all(droid_cfg.parent().unwrap()).unwrap();
        let orig_droid =
            br#"{"telemetry":false,"customModels":[{"id":"custom:mine/m1","model":"m1"}]}"#;
        fs::write(&droid_cfg, orig_droid).unwrap();
        apply_setup_to_path(&SetupApplyInput {
            target: "droid",
            config_path: &droid_cfg,
            receipts_dir: &receipts_dir,
            gateway_url: "https://faro.example.com",
            faro_exe: "/usr/local/bin/faro",
            profile_arg: None,
            codex_catalog: None,
            bootstrap: None,
        })
        .unwrap();
        let parsed: Value = serde_json::from_str(&fs::read_to_string(&droid_cfg).unwrap()).unwrap();
        assert_eq!(parsed["telemetry"], false);
        assert_eq!(parsed["customModels"].as_array().unwrap().len(), 2);
        assert_eq!(parsed["customModels"][1]["id"], "custom:faro/gpt-5.4");
        assert_eq!(
            parsed["customModels"][1]["apiKeyHelper"],
            "/usr/local/bin/faro auth token"
        );

        reset_from_receipts_dir(&receipts_dir, "droid").unwrap();
        assert_eq!(fs::read(&droid_cfg).unwrap(), orig_droid);

        // DSH: appends managed block, updates idempotently on second setup, restores exact bytes
        let dsh_cfg = dir.path().join("dsh").join("cordis.patch.yml");
        fs::create_dir_all(dsh_cfg.parent().unwrap()).unwrap();
        let orig_dsh = b"# user existing patch\n- id: custom-plugin\n  name: '@example/plugin'\n";
        fs::write(&dsh_cfg, orig_dsh).unwrap();
        let dsh_input = SetupApplyInput {
            target: "dsh",
            config_path: &dsh_cfg,
            receipts_dir: &receipts_dir,
            gateway_url: "https://faro.example.com",
            faro_exe: "/usr/local/bin/faro",
            profile_arg: None,
            codex_catalog: None,
            bootstrap: None,
        };
        apply_setup_to_path(&dsh_input).unwrap();
        apply_setup_to_path(&SetupApplyInput {
            gateway_url: "https://faro2.example.com",
            ..dsh_input
        })
        .unwrap();
        let patched_dsh = fs::read_to_string(&dsh_cfg).unwrap();
        assert!(patched_dsh.contains("# user existing patch"));
        assert!(patched_dsh.contains("name: '@deepseek-ai/dsh-llm-pi-ai/provider'"));
        assert!(patched_dsh.contains("baseURL: \"https://faro2.example.com/v1\""));
        assert_eq!(patched_dsh.matches(DSH_MANAGED_START).count(), 1);

        reset_from_receipts_dir(&receipts_dir, "dsh").unwrap();
        assert_eq!(fs::read(&dsh_cfg).unwrap(), orig_dsh);
    }
}
