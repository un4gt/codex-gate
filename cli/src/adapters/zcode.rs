use serde_json::json;

use crate::adapters::{AgentAdapter, LaunchContext, model_routes, resolve_program};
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
        let base_v1 = format!("{}/v1", crate::config::gateway_root(ctx.gateway_url));
        let routes = model_routes(
            ctx.bootstrap,
            ctx.requested_model,
            &["chat_completions"],
            "gpt-5.4",
        )?;
        let model_ids: Vec<_> = routes.iter().map(|m| m.id).collect();

        // ZCode loads these as a pair. It reads the selection from the personal
        // document and the model capabilities from the builtin document.
        let builtin_cfg = json!({
            "schemaVersion": 1,
            "revision": 0,
            "config": {
                "providerConfigRules": { "providerRules": [], "templateRules": [] },
                "modelConfigRules": {
                    "builtinProviderModelRules": [],
                    "modelApiRules": [],
                    "providerSiteRules": [],
                    "templateModelRules": [],
                    "modelRules": [{
                        "modelMatch": ".*",
                        "config": {
                            "enabled": true,
                            "properties": {
                                "inputFormat": { "supportsText": true },
                                "outputFormat": { "supportsText": true },
                                "supportsToolCall": true,
                                "requiresMfjsToolSchema": false,
                                "supportsMidConversationSystem": false,
                            },
                            "optionSpecs": {
                                "reasoningLevel": { "map": "{}", "values": ["disabled"] }
                            }
                        }
                    }]
                }
            }
        });
        let personal_cfg = json!({
            "schemaVersion": 1,
            "config": {
                "providerOrder": ["faro"],
                "providerConfigRules": {
                    "providerRules": [{
                        "providerId": "faro",
                        "providerName": "Faro",
                        "enabled": true,
                        "config": {
                            "access": { "type": "api-key", "apiKey": ctx.api_key },
                            "api": { "type": "openai-chat-completions", "baseUrl": base_v1 },
                            "group": "standard-personal",
                            "personalModelIds": model_ids
                        }
                    }]
                },
                "modelConfigRules": { "manualProviderModelRules": [], "providerModelRules": [] },
                "defaultModelSelection": {
                    "providerId": "faro",
                    "modelId": model_ids[0],
                    "options": { "reasoningLevel": "disabled" }
                }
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
        assert_eq!(
            parsed["config"]["defaultModelSelection"]["modelId"],
            "glm-4.7"
        );
    }
}
