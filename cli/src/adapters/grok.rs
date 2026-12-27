use serde_json::{Map, Value, json};

use crate::adapters::{AgentAdapter, LaunchContext, model_routes, resolve_program};
use crate::error::CliResult;
use crate::runner::{EphemeralFilePreview, LaunchPlan};

pub struct GrokAdapter;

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

        let models = model_routes(
            ctx.bootstrap,
            ctx.requested_model,
            &["responses", "messages", "chat_completions"],
            "gpt-5.4",
        )?;
        let root = crate::config::gateway_root(ctx.gateway_url);
        let base_v1 = format!("{root}/v1");
        let default_model = models[0].id;
        let mut model_table = Map::new();
        for route in models {
            let model_id = route.id;
            let backend = route.protocol;
            let url = if backend == "messages" {
                root
            } else {
                &base_v1
            };
            model_table.insert(
                model_id.to_string(),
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
                ("GROK_MODELS_BASE_URL".to_string(), base_v1.clone()),
                ("GROK_XAI_API_BASE_URL".to_string(), base_v1.clone()),
                (
                    "GROK_MODELS_LIST_URL".to_string(),
                    format!("{base_v1}/models"),
                ),
                (
                    "GROK_CONFIG_PATH".to_string(),
                    config_path.to_string_lossy().into_owned(),
                ),
            ],
            env_remove: vec![
                "GROK_CONFIG".to_string(),
                "GROK_CODE_XAI_API_KEY".into(),
                "GROK_DEPLOYMENT_KEY".into(),
            ],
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
