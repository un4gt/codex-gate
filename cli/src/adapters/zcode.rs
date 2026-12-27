use serde_json::json;

use crate::adapters::{AgentAdapter, LaunchContext, resolve_program};
use crate::error::CliResult;
use crate::runner::{EphemeralFilePreview, LaunchPlan};

pub struct ZCodeAdapter;

impl AgentAdapter for ZCodeAdapter {
    fn id(&self) -> &'static str {
        "zcode"
    }

    fn display_name(&self) -> &'static str {
        "ZCode"
    }

    fn executables(&self) -> &'static [&'static str] {
        &["zcode"]
    }

    fn prepare(&self, ctx: &LaunchContext<'_>) -> CliResult<LaunchPlan> {
        let program = resolve_program(self, ctx.dry_run)?;
        let base = ctx.gateway_url.trim().trim_end_matches('/');
        let base_v1 = if base.ends_with("/v1") {
            base.to_string()
        } else {
            format!("{base}/v1")
        };

        let mut model_ids: Vec<String> = Vec::new();
        if let Some(requested) = ctx.requested_model {
            model_ids.push(requested.to_string());
        }
        if let Some(info) = ctx.bootstrap {
            for m in &info.models {
                if m.protocols
                    .iter()
                    .any(|p| p == "chat_completions" || p == "responses")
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

        let model_rules: Vec<_> = model_ids
            .iter()
            .map(|id| {
                json!({
                    "id": id,
                    "providerId": "faro",
                    "name": id,
                    "protocol": "openai-chat-completions",
                })
            })
            .collect();

        // ZCode requires BOTH ZCODE_BUILTIN_PROVIDER_CONFIG_FILE and
        // ZCODE_PERSONAL_PROVIDER_CONFIG_FILE to be set together, and has no `--model`
        // root CLI flag (model selection is injected via `defaultModelSelection`).
        let builtin_cfg = json!({
            "schemaVersion": 1,
            "providerConfigRules": [],
            "modelConfigRules": [],
        });
        let personal_cfg = json!({
            "schemaVersion": 1,
            "providerConfigRules": [
                {
                    "id": "faro",
                    "name": "Faro",
                    "protocol": "openai-chat-completions",
                    "baseUrl": base_v1,
                    "access": {
                        "type": "api-key",
                        "apiKey": ctx.api_key,
                    }
                }
            ],
            "modelConfigRules": model_rules,
            "defaultModelSelection": {
                "providerId": "faro",
                "modelId": default_model,
            }
        });

        let builtin_pretty = serde_json::to_string_pretty(&builtin_cfg)?;
        let personal_pretty = serde_json::to_string_pretty(&personal_cfg)?;
        let builtin_path = ctx
            .ephemeral
            .write_secret_file("zcode-builtin.json", builtin_pretty.as_bytes())?;
        let personal_path = ctx
            .ephemeral
            .write_secret_file("zcode-personal.json", personal_pretty.as_bytes())?;

        Ok(LaunchPlan {
            program,
            args: ctx.passthrough_args.to_vec(),
            env_set: vec![
                (
                    "ZCODE_BUILTIN_PROVIDER_CONFIG_FILE".to_string(),
                    builtin_path.to_string_lossy().into_owned(),
                ),
                (
                    "ZCODE_PERSONAL_PROVIDER_CONFIG_FILE".to_string(),
                    personal_path.to_string_lossy().into_owned(),
                ),
            ],
            env_remove: Vec::new(),
            generated_files: vec![
                EphemeralFilePreview {
                    path: builtin_path,
                    content: builtin_pretty,
                },
                EphemeralFilePreview {
                    path: personal_path,
                    content: personal_pretty,
                },
            ],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::EphemeralDir;

    #[test]
    fn zcode_adapter_sets_both_provider_config_files_and_default_model() {
        let ephemeral = EphemeralDir::create("test-zcode").unwrap();
        let ctx = LaunchContext {
            gateway_url: "https://gate.example.com",
            api_key: "cg_zcode_secret",
            requested_model: Some("glm-4.7"),
            bootstrap: None,
            passthrough_args: &[],
            ephemeral: &ephemeral,
            no_ws: false,
            no_telemetry: false,
            dry_run: true,
        };
        let plan = ZCodeAdapter.prepare(&ctx).unwrap();
        assert!(
            plan.env_set
                .iter()
                .any(|(k, _)| k == "ZCODE_BUILTIN_PROVIDER_CONFIG_FILE")
        );
        assert!(
            plan.env_set
                .iter()
                .any(|(k, _)| k == "ZCODE_PERSONAL_PROVIDER_CONFIG_FILE")
        );
        let parsed: serde_json::Value =
            serde_json::from_str(&plan.generated_files[1].content).unwrap();
        assert_eq!(parsed["defaultModelSelection"]["modelId"], "glm-4.7");
    }
}
