use serde_json::{Map, Value, json};

use crate::adapters::{AgentAdapter, LaunchContext, resolve_program};
use crate::error::CliResult;
use crate::runner::{EphemeralFilePreview, LaunchPlan};

pub struct GrokAdapter;

fn select_backend(model: &str, ctx: &LaunchContext<'_>) -> (&'static str, String) {
    let base = ctx.gateway_url.trim().trim_end_matches('/');
    let root = base
        .strip_suffix("/v1")
        .unwrap_or(base)
        .trim_end_matches('/');
    let base_v1 = format!("{root}/v1");

    if let Some(info) = ctx.bootstrap
        && let Some(found) = info.models.iter().find(|m| m.id == model)
    {
        if found.protocols.iter().any(|p| p == "responses") {
            return ("responses", base_v1);
        }
        if found.protocols.iter().any(|p| p == "messages") {
            return ("messages", root.to_string());
        }
        if found.protocols.iter().any(|p| p == "chat_completions") {
            return ("chat_completions", base_v1);
        }
    }

    if model.to_ascii_lowercase().contains("claude") {
        ("messages", root.to_string())
    } else {
        ("responses", base_v1)
    }
}

impl AgentAdapter for GrokAdapter {
    fn id(&self) -> &'static str {
        "grok"
    }

    fn display_name(&self) -> &'static str {
        "Grok Build"
    }

    fn executables(&self) -> &'static [&'static str] {
        &["grok"]
    }

    fn prepare(&self, ctx: &LaunchContext<'_>) -> CliResult<LaunchPlan> {
        let program = resolve_program(self, ctx.dry_run)?;

        let mut model_ids: Vec<String> = Vec::new();
        if let Some(requested) = ctx.requested_model {
            model_ids.push(requested.to_string());
        }
        if let Some(info) = ctx.bootstrap {
            for m in &info.models {
                if m.protocols
                    .iter()
                    .any(|p| matches!(p.as_str(), "responses" | "chat_completions" | "messages"))
                    && !model_ids.iter().any(|existing| existing == &m.id)
                {
                    model_ids.push(m.id.clone());
                }
            }
        }
        if model_ids.is_empty() {
            model_ids.push("gpt-5.4".to_string());
        }

        let default_model = model_ids[0].clone();
        let mut model_table = Map::new();
        for model_id in &model_ids {
            let (backend, url) = select_backend(model_id, ctx);
            model_table.insert(
                model_id.clone(),
                json!({
                    "model": model_id,
                    "base_url": url,
                    "env_key": "FARO_API_KEY",
                    "api_backend": backend,
                }),
            );
        }

        let overlay = json!({
            "models": {
                "default": default_model,
            },
            "model": Value::Object(model_table),
        });
        let overlay_pretty = serde_json::to_string_pretty(&overlay)?;
        let config_path = ctx
            .ephemeral
            .write_secret_file("grok-config.json", overlay_pretty.as_bytes())?;

        let mut args = Vec::new();
        if let Some(model) = ctx.requested_model {
            args.push("--model".to_string());
            args.push(model.to_string());
        }
        args.extend(ctx.passthrough_args.iter().cloned());

        Ok(LaunchPlan {
            program,
            args,
            env_set: vec![
                ("FARO_API_KEY".to_string(), ctx.api_key.to_string()),
                ("XAI_API_KEY".to_string(), ctx.api_key.to_string()),
                (
                    "GROK_CONFIG_PATH".to_string(),
                    config_path.to_string_lossy().into_owned(),
                ),
            ],
            env_remove: vec!["GROK_CONFIG".to_string()],
            generated_files: vec![EphemeralFilePreview {
                path: config_path,
                content: overlay_pretty,
            }],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::EphemeralDir;

    #[test]
    fn grok_adapter_generates_overlay_referencing_env_key() {
        let ephemeral = EphemeralDir::create("test-grok").unwrap();
        let ctx = LaunchContext {
            gateway_url: "https://gate.example.com",
            api_key: "cg_grok_secret",
            requested_model: Some("claude-sonnet-4-5"),
            bootstrap: None,
            passthrough_args: &[],
            ephemeral: &ephemeral,
            no_ws: false,
            no_telemetry: false,
            dry_run: true,
        };
        let plan = GrokAdapter.prepare(&ctx).unwrap();
        assert!(!plan.generated_files[0].content.contains("cg_grok_secret"));
        let parsed: Value = serde_json::from_str(&plan.generated_files[0].content).unwrap();
        assert_eq!(parsed["models"]["default"], "claude-sonnet-4-5");
        assert_eq!(
            parsed["model"]["claude-sonnet-4-5"]["api_backend"],
            "messages"
        );
        assert_eq!(
            parsed["model"]["claude-sonnet-4-5"]["base_url"],
            "https://gate.example.com"
        );
        assert!(plan.env_remove.contains(&"GROK_CONFIG".to_string()));
    }
}
