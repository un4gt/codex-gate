use std::fs;
use std::path::PathBuf;

use serde_json::{Map, Value, json};

use crate::adapters::{AgentAdapter, LaunchContext, resolve_program};
use crate::client::BootstrapInfo;
use crate::error::CliResult;
use crate::runner::{EphemeralFilePreview, LaunchPlan};

pub struct DroidAdapter;

pub fn build_droid_custom_models(
    gateway_url: &str,
    requested_model: Option<&str>,
    bootstrap: Option<&BootstrapInfo>,
    helper: Option<&str>,
) -> CliResult<Vec<Value>> {
    let root = crate::config::gateway_root(gateway_url);
    let base_v1 = format!("{root}/v1");
    let routes = super::model_routes(
        bootstrap,
        requested_model,
        &["responses", "messages", "chat_completions"],
        "gpt-5.4",
    )?;
    Ok(routes
        .iter()
        .enumerate()
        .map(|(idx, route)| {
            let model_id = route.id;
            let (provider, base_url) = match route.protocol {
                "messages" => ("anthropic", root),
                "responses" => ("openai", base_v1.as_str()),
                _ => ("generic-chat-completion-api", base_v1.as_str()),
            };
            let mut custom = json!({
                "model": model_id,
                "id": format!("custom:faro/{model_id}"),
                "index": idx,
                "baseUrl": base_url,
                "displayName": format!("Faro / {model_id}"),
                "provider": provider,
                "maxOutputTokens": 32_768,
            });
            if let Some(cmd) = helper {
                custom["apiKeyHelper"] = json!(cmd);
                custom["apiKeyHelperTtlMs"] = json!(60_000);
            } else {
                custom["apiKey"] = json!("${FARO_API_KEY}");
            }
            custom
        })
        .collect())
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
    // Keep the initial session on Faro even when Factory has a saved first-party model.
    if let Some(id) = faro_models.first().and_then(|model| model.get("id")) {
        root.insert("model".into(), id.clone());
    }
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
        let (cli_settings, passthrough) = super::extract_settings(ctx.passthrough_args)?;

        // Non-destructively merge existing ~/.factory/settings.json (if any) into an ephemeral
        // `--settings` JSON so the user's real settings file is never modified.
        let base_settings = cli_settings.or_else(|| {
            let path = default_factory_settings_path()?;
            let raw = fs::read_to_string(path).ok()?;
            serde_json::from_str::<Value>(&raw).ok()
        });

        let faro_models =
            build_droid_custom_models(ctx.gateway_url, ctx.requested_model, ctx.bootstrap, None)?;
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
