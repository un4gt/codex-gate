use serde_json::json;

use crate::adapters::{AgentAdapter, LaunchContext, model_routes, resolve_program};
use crate::error::CliResult;
use crate::runner::{EphemeralFilePreview, LaunchPlan};

pub struct ClineAdapter;

impl AgentAdapter for ClineAdapter {
    fn id(&self) -> &'static str {
        "cline"
    }

    fn display_name(&self) -> &'static str {
        "Cline CLI"
    }

    fn executables(&self) -> &'static [&'static str] {
        &["cline"]
    }

    fn prepare(&self, ctx: &LaunchContext<'_>) -> CliResult<LaunchPlan> {
        let program = resolve_program(self, ctx.dry_run)?;
        let base_v1 = format!("{}/v1", crate::config::gateway_root(ctx.gateway_url));
        let routes = model_routes(
            ctx.bootstrap,
            ctx.requested_model,
            &["chat_completions", "responses", "messages"],
            "gpt-5.4",
        )?;
        let model_id = routes[0].id;
        let (provider, client, protocol) = match routes[0].protocol {
            "responses" => ("openai-compatible", "openai", "openai-responses"),
            "messages" => ("anthropic", "anthropic", "anthropic"),
            _ => ("openai-compatible", "openai-compatible", "openai-chat"),
        };

        // IMPORTANT: Cline's root `-k/--key` persists the API key to disk, so we ALWAYS
        // isolate CLINE_DIR + --config + --data-dir inside an ephemeral 0700 directory so
        // the user's real ~/.cline is never modified.
        let data_dir = ctx.ephemeral.path().join("data");
        // Cline 3 reads this store before environment credentials. This private,
        // one-shot store has no prior update, so use the Unix epoch for its required timestamp.
        let store = json!({
            "version": 1,
            "lastUsedProvider": provider,
            "providers": {
                (provider): {
                    "settings": {
                        "provider": provider,
                        "client": client,
                        "protocol": protocol,
                        "model": model_id,
                        "baseUrl": base_v1,
                        "apiKey": ctx.api_key,
                    },
                    "tokenSource": "manual",
                    "updatedAt": "1970-01-01T00:00:00Z",
                }
            }
        });
        let store_content = serde_json::to_string_pretty(&store)?;
        let store_path = ctx
            .ephemeral
            .write_secret_file("data/settings/providers.json", store_content.as_bytes())?;

        // Keep the legacy state for older CLI builds.
        let settings = json!({
            "apiProvider": "openai",
            "openAiBaseUrl": base_v1,
            "openAiApiKey": ctx.api_key,
            "openAiModelId": model_id,
            "planModeApiProvider": "openai",
            "actModeApiProvider": "openai",
            "planModeOpenAiModelId": model_id,
            "actModeOpenAiModelId": model_id,
            "welcomeViewCompleted": true,
        });
        let settings_pretty = serde_json::to_string_pretty(&settings)?;
        let settings_path = ctx
            .ephemeral
            .write_secret_file("data/globalState.json", settings_pretty.as_bytes())?;

        let mut args = vec![
            "--config".to_string(),
            ctx.ephemeral.path().to_string_lossy().into_owned(),
            "--data-dir".to_string(),
            data_dir.to_string_lossy().into_owned(),
            "-P".to_string(),
            provider.to_string(),
            "-m".to_string(),
            model_id.to_string(),
        ];
        args.extend(ctx.passthrough_args.iter().cloned());

        Ok(LaunchPlan {
            program,
            args,
            env_set: vec![
                (
                    "CLINE_DIR".to_string(),
                    ctx.ephemeral.path().to_string_lossy().into_owned(),
                ),
                ("OPENAI_BASE_URL".to_string(), base_v1),
                ("OPENAI_API_KEY".to_string(), ctx.api_key.to_string()),
                ("FARO_API_KEY".to_string(), ctx.api_key.to_string()),
            ],
            env_remove: vec!["CLINE_DATA_DIR".into()],
            generated_files: vec![
                EphemeralFilePreview {
                    path: settings_path,
                    content: settings_pretty,
                },
                EphemeralFilePreview {
                    path: store_path,
                    content: store_content,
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
    fn cline_adapter_isolates_state_dir_and_never_passes_root_k_flag() {
        let ephemeral = EphemeralDir::create("test-cline").unwrap();
        let ctx = LaunchContext {
            gateway_url: "http://127.0.0.1:8080",
            api_key: "cg_cline_secret",
            requested_model: Some("gpt-5.4"),
            bootstrap: None,
            passthrough_args: &[],
            ephemeral: &ephemeral,
            no_ws: false,
            no_telemetry: false,
            dry_run: true,
        };
        let plan = ClineAdapter.prepare(&ctx).unwrap();
        assert!(!plan.args.contains(&"-k".to_string()));
        assert!(!plan.args.iter().any(|a| a.contains("cg_cline_secret")));
        assert!(plan.args.contains(&"--config".to_string()));
        assert!(plan.args.contains(&"--data-dir".to_string()));
        assert!(plan.env_set.iter().any(|(k, _)| k == "CLINE_DIR"));
    }
}
