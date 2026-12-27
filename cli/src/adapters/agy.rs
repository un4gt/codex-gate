use serde_json::{Map, Value, json};

use crate::adapters::{AgentAdapter, LaunchContext, resolve_program};
use crate::error::CliResult;
use crate::runner::{EphemeralFilePreview, LaunchPlan};

pub struct AgyAdapter;

impl AgentAdapter for AgyAdapter {
    fn id(&self) -> &'static str {
        "agy"
    }

    fn display_name(&self) -> &'static str {
        "Antigravity CLI"
    }

    fn executables(&self) -> &'static [&'static str] {
        &["agy"]
    }

    fn prepare(&self, ctx: &LaunchContext<'_>) -> CliResult<LaunchPlan> {
        let program = resolve_program(self, ctx.dry_run)?;
        let origin = ctx.gateway_url.trim().trim_end_matches('/').to_string();

        let mut gemini_models: Vec<String> = Vec::new();
        if let Some(requested) = ctx.requested_model {
            gemini_models.push(requested.to_string());
        }
        if let Some(bootstrap) = ctx.bootstrap {
            for model in &bootstrap.models {
                if model.protocols.iter().any(|p| p == "gemini")
                    && !gemini_models.iter().any(|m| m == &model.id)
                {
                    gemini_models.push(model.id.clone());
                }
            }
        }
        if gemini_models.is_empty() {
            gemini_models.push("gemini-2.5-pro".to_string());
        }

        // Verified against real `agy 1.5.30`: `customModelsConfig.customModels` is a JSON map keyed
        // by modelId using `gemini-api://<modelId>` and `apiProvider: "API_PROVIDER_GOOGLE_GEMINI"`.
        let mut custom_models = Map::new();
        for model_id in &gemini_models {
            custom_models.insert(
                model_id.clone(),
                json!({
                    "modelId": model_id,
                    "modelName": format!("gemini-api://{model_id}"),
                    "label": format!("Faro / {model_id}"),
                    "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
                }),
            );
        }

        let settings = json!({
            "modelProvider": "gemini",
            "customModelsConfig": {
                "customModels": Value::Object(custom_models),
            },
        });
        let settings_pretty = serde_json::to_string_pretty(&settings)?;
        let settings_path = ctx
            .ephemeral
            .write_secret_file("agy-settings.json", settings_pretty.as_bytes())?;

        let mut args = vec![
            "--settings".to_string(),
            settings_path.to_string_lossy().into_owned(),
        ];
        if let Some(requested) = ctx.requested_model {
            args.push("--model".to_string());
            args.push(requested.to_string());
        }
        args.extend(ctx.passthrough_args.iter().cloned());

        Ok(LaunchPlan {
            program,
            args,
            env_set: vec![
                ("GEMINI_API_KEY".to_string(), ctx.api_key.to_string()),
                ("GOOGLE_GEMINI_BASE_URL".to_string(), origin),
            ],
            env_remove: vec![
                "AGY_ADC_AUTH".to_string(),
                "GOOGLE_API_KEY".to_string(),
                "GOOGLE_GENAI_USE_VERTEXAI".to_string(),
                "GOOGLE_GENAI_USE_GCA".to_string(),
            ],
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
    use crate::client::{BootstrapEndpoints, BootstrapInfo, BootstrapKeyInfo, BootstrapModel};
    use crate::runner::EphemeralDir;

    #[test]
    fn agy_adapter_filters_gemini_models_and_sets_model_provider() {
        let ephemeral = EphemeralDir::create("test-agy").unwrap();
        let bootstrap = BootstrapInfo {
            server_version: "v0.0.66-beta".to_string(),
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
            models: vec![
                BootstrapModel {
                    id: "gpt-5.4".to_string(),
                    protocols: vec!["responses".to_string()],
                    is_route_rule: false,
                },
                BootstrapModel {
                    id: "gemini-2.5-flash".to_string(),
                    protocols: vec!["gemini".to_string()],
                    is_route_rule: false,
                },
            ],
        };
        let ctx = LaunchContext {
            gateway_url: "http://127.0.0.1:8080",
            api_key: "cg_agy_key",
            requested_model: Some("gemini-2.5-pro"),
            bootstrap: Some(&bootstrap),
            passthrough_args: &[],
            ephemeral: &ephemeral,
            no_ws: false,
            no_telemetry: false,
            dry_run: true,
        };
        let plan = AgyAdapter.prepare(&ctx).unwrap();
        let parsed: Value = serde_json::from_str(&plan.generated_files[0].content).unwrap();
        assert_eq!(parsed["modelProvider"], "gemini");
        let models = parsed["customModelsConfig"]["customModels"]
            .as_object()
            .unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(
            models["gemini-2.5-pro"]["modelName"],
            "gemini-api://gemini-2.5-pro"
        );
        assert_eq!(
            models["gemini-2.5-pro"]["apiProvider"],
            "API_PROVIDER_GOOGLE_GEMINI"
        );
        assert_eq!(
            models["gemini-2.5-flash"]["modelName"],
            "gemini-api://gemini-2.5-flash"
        );
        assert!(plan.args.contains(&"gemini-2.5-pro".to_string()));
        assert!(plan.env_remove.contains(&"AGY_ADC_AUTH".to_string()));
    }
}
