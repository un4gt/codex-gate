use serde_json::json;

use crate::adapters::{AgentAdapter, LaunchContext, resolve_program};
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
        let base = ctx.gateway_url.trim().trim_end_matches('/');
        let base_v1 = if base.ends_with("/v1") {
            base.to_string()
        } else {
            format!("{base}/v1")
        };

        let model_id = ctx
            .requested_model
            .map(ToOwned::to_owned)
            .or_else(|| {
                ctx.bootstrap.and_then(|info| {
                    info.models
                        .iter()
                        .find(|m| {
                            m.protocols
                                .iter()
                                .any(|p| p == "chat_completions" || p == "responses")
                        })
                        .map(|m| m.id.clone())
                })
            })
            .unwrap_or_else(|| "gpt-5.4".to_string());

        // IMPORTANT: Cline's root `-k/--key` persists the API key to disk, so we ALWAYS
        // isolate CLINE_DIR + --config + --data-dir inside an ephemeral 0700 directory so
        // the user's real ~/.cline is never modified.
        let data_dir = ctx.ephemeral.path().join("data");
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
            "openai-compatible".to_string(),
            "-m".to_string(),
            model_id,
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
