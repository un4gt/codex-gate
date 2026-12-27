use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::adapters::{AgentAdapter, LaunchContext, resolve_program};
use crate::client::BootstrapInfo;
use crate::error::CliResult;
use crate::runner::{EphemeralFilePreview, LaunchPlan};

pub struct DroidAdapter;

pub fn select_droid_provider(
    model_id: &str,
    gateway_url: &str,
    bootstrap: Option<&BootstrapInfo>,
) -> (&'static str, String) {
    let base = gateway_url.trim().trim_end_matches('/');
    let root = base
        .strip_suffix("/v1")
        .unwrap_or(base)
        .trim_end_matches('/');
    let base_v1 = format!("{root}/v1");

    if let Some(info) = bootstrap
        && let Some(found) = info.models.iter().find(|m| m.id == model_id)
    {
        if found.protocols.iter().any(|p| p == "messages") {
            // Factory Droid appends `/v1/messages` to `anthropic` baseUrl.
            return ("anthropic", root.to_string());
        }
        if found.protocols.iter().any(|p| p == "responses") {
            return ("openai", base_v1);
        }
        if found.protocols.iter().any(|p| p == "chat_completions") {
            return ("generic-chat-completion-api", base_v1);
        }
    }

    if model_id.to_ascii_lowercase().contains("claude") {
        ("anthropic", root.to_string())
    } else {
        ("openai", base_v1)
    }
}

pub fn build_droid_custom_models(
    gateway_url: &str,
    requested_model: Option<&str>,
    bootstrap: Option<&BootstrapInfo>,
) -> Vec<Value> {
    let mut model_ids: Vec<String> = Vec::new();
    if let Some(requested) = requested_model {
        model_ids.push(requested.to_string());
    }
    if let Some(info) = bootstrap {
        for m in &info.models {
            if m.protocols
                .iter()
                .any(|p| matches!(p.as_str(), "messages" | "responses" | "chat_completions"))
                && !model_ids.iter().any(|existing| existing == &m.id)
            {
                model_ids.push(m.id.clone());
            }
        }
    }
    if model_ids.is_empty() {
        model_ids.push("gpt-5.4".to_string());
    }

    model_ids
        .iter()
        .enumerate()
        .map(|(idx, model_id)| {
            let (provider, base_url) = select_droid_provider(model_id, gateway_url, bootstrap);
            json!({
                "model": model_id,
                "id": format!("custom:faro/{model_id}"),
                "index": idx,
                "baseUrl": base_url,
                "apiKey": "${FARO_API_KEY}",
                "displayName": format!("Faro / {model_id}"),
                "provider": provider,
                "maxOutputTokens": 32_768,
            })
        })
        .collect()
}

pub fn merge_droid_settings_object(
    existing: Option<Value>,
    faro_models: Vec<Value>,
    no_telemetry: bool,
) -> Value {
    let mut root = match existing {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    };

    // Preserve any user-defined non-Faro custom models while replacing old `custom:faro/*` entries.
    let mut merged_models: Vec<Value> = match root.remove("customModels") {
        Some(Value::Array(items)) => items
            .into_iter()
            .filter(|entry| {
                !entry
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id.starts_with("custom:faro/"))
            })
            .collect(),
        _ => Vec::new(),
    };
    let start_index = merged_models.len();
    for (offset, mut model) in faro_models.into_iter().enumerate() {
        if let Some(obj) = model.as_object_mut() {
            obj.insert("index".to_string(), json!(start_index + offset));
        }
        merged_models.push(model);
    }

    root.insert("customModels".to_string(), Value::Array(merged_models));
    if no_telemetry {
        root.insert("telemetry".to_string(), Value::Bool(false));
    }
    Value::Object(root)
}

fn default_factory_settings_path() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("FACTORY_CONFIG_DIR")
        && !dir.trim().is_empty()
    {
        return Some(PathBuf::from(dir.trim()).join("settings.json"));
    }
    Some(dirs::home_dir()?.join(".factory").join("settings.json"))
}

fn extract_user_settings_arg(args: &[String]) -> (Option<Value>, Vec<String>) {
    let mut passthrough = Vec::with_capacity(args.len());
    let mut raw_override: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--settings" {
            if let Some(next) = args.get(i + 1) {
                raw_override = Some(next.clone());
                i += 2;
                continue;
            }
        } else if let Some(rest) = arg.strip_prefix("--settings=") {
            raw_override = Some(rest.to_string());
            i += 1;
            continue;
        }
        passthrough.push(arg.clone());
        i += 1;
    }

    let parsed = raw_override.and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.starts_with('{') {
            serde_json::from_str::<Value>(trimmed).ok()
        } else if Path::new(trimmed).is_file() {
            fs::read_to_string(trimmed)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        } else {
            None
        }
    });

    (parsed, passthrough)
}

impl AgentAdapter for DroidAdapter {
    fn id(&self) -> &'static str {
        "droid"
    }

    fn display_name(&self) -> &'static str {
        "Factory Droid"
    }

    fn executables(&self) -> &'static [&'static str] {
        &["droid"]
    }

    fn prepare(&self, ctx: &LaunchContext<'_>) -> CliResult<LaunchPlan> {
        let program = resolve_program(self, ctx.dry_run)?;
        let (cli_settings, passthrough) = extract_user_settings_arg(ctx.passthrough_args);

        // Non-destructively merge existing ~/.factory/settings.json (if any) into an ephemeral
        // `--settings` JSON so the user's real settings file is never modified.
        let base_settings = cli_settings.or_else(|| {
            let path = default_factory_settings_path()?;
            let raw = fs::read_to_string(path).ok()?;
            serde_json::from_str::<Value>(&raw).ok()
        });

        let faro_models =
            build_droid_custom_models(ctx.gateway_url, ctx.requested_model, ctx.bootstrap);
        let merged = merge_droid_settings_object(base_settings, faro_models, ctx.no_telemetry);
        let settings_pretty = serde_json::to_string_pretty(&merged)?;
        let settings_path = ctx
            .ephemeral
            .write_secret_file("droid-settings.json", settings_pretty.as_bytes())?;

        let mut args = vec![
            "--settings".to_string(),
            settings_path.to_string_lossy().into_owned(),
        ];
        match passthrough.first().map(String::as_str) {
            Some("exec") => {
                args.push("exec".to_string());
                if let Some(model) = ctx.requested_model {
                    args.push("-m".to_string());
                    args.push(format!("custom:faro/{model}"));
                }
                args.extend(passthrough.iter().skip(1).cloned());
            }
            _ => {
                if let Some(model) = ctx.requested_model {
                    args.push("-m".to_string());
                    args.push(format!("custom:faro/{model}"));
                }
                args.extend(passthrough);
            }
        }

        Ok(LaunchPlan {
            program,
            args,
            env_set: vec![("FARO_API_KEY".to_string(), ctx.api_key.to_string())],
            env_remove: Vec::new(),
            generated_files: vec![EphemeralFilePreview {
                path: settings_path,
                content: settings_pretty,
            }],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::EphemeralDir;

    #[test]
    fn droid_adapter_generates_custom_models_without_leaking_key() {
        let ephemeral = EphemeralDir::create("test-droid").unwrap();
        let passthrough = vec![
            "--settings".to_string(),
            r#"{"theme":"dark","customModels":[{"id":"custom:user/mine","model":"local"}]}"#
                .to_string(),
            "exec".to_string(),
            "hello".to_string(),
        ];
        let ctx = LaunchContext {
            gateway_url: "https://gate.example.com/v1/",
            api_key: "cg_droid_secret",
            requested_model: Some("claude-sonnet-4-5"),
            bootstrap: None,
            passthrough_args: &passthrough,
            ephemeral: &ephemeral,
            no_ws: false,
            no_telemetry: true,
            dry_run: true,
        };
        let plan = DroidAdapter.prepare(&ctx).unwrap();
        assert!(!plan.args.iter().any(|a| a.contains("cg_droid_secret")));
        assert!(!plan.generated_files[0].content.contains("cg_droid_secret"));
        assert_eq!(plan.args[0], "--settings");
        assert_eq!(plan.args[2], "exec");
        assert_eq!(plan.args[3], "-m");
        assert_eq!(plan.args[4], "custom:faro/claude-sonnet-4-5");

        let parsed: Value = serde_json::from_str(&plan.generated_files[0].content).unwrap();
        assert_eq!(parsed["theme"], "dark");
        assert_eq!(parsed["telemetry"], false);
        let models = parsed["customModels"].as_array().unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0]["id"], "custom:user/mine");
        assert_eq!(models[1]["id"], "custom:faro/claude-sonnet-4-5");
        assert_eq!(models[1]["provider"], "anthropic");
        assert_eq!(models[1]["baseUrl"], "https://gate.example.com");
        assert_eq!(models[1]["apiKey"], "${FARO_API_KEY}");
    }
}
