use crate::adapters::{AgentAdapter, LaunchContext, resolve_program};
use crate::error::CliResult;
use crate::runner::LaunchPlan;

pub struct UnrealAdapter;

fn choose_unreal_provider(model: Option<&str>, ctx: &LaunchContext<'_>) -> (&'static str, String) {
    let base = ctx.gateway_url.trim().trim_end_matches('/');
    let root = base
        .strip_suffix("/v1")
        .unwrap_or(base)
        .trim_end_matches('/');
    let base_v1 = format!("{root}/v1");

    // Unreal Agent has NO `/v1/chat/completions` client; it ONLY speaks OpenAI Responses
    // (`openai` -> `<baseURL>/responses`) or Anthropic Messages (`anthropic` -> `<baseURL>/messages`).
    if let Some(m) = model {
        if let Some(info) = ctx.bootstrap
            && let Some(found) = info.models.iter().find(|item| item.id == m)
        {
            if found.protocols.iter().any(|p| p == "responses") {
                return ("openai", base_v1);
            }
            if found.protocols.iter().any(|p| p == "messages") {
                return ("anthropic", base_v1);
            }
        }
        if m.to_ascii_lowercase().contains("claude") {
            return ("anthropic", base_v1);
        }
    }
    ("openai", base_v1)
}

impl AgentAdapter for UnrealAdapter {
    fn id(&self) -> &'static str {
        "unreal"
    }

    fn display_name(&self) -> &'static str {
        "Unreal Agent"
    }

    fn executables(&self) -> &'static [&'static str] {
        &[
            "unreal-agent",
            "unreal-agent-tui",
            "uat",
            "unreal-agent-runner",
        ]
    }

    fn prepare(&self, ctx: &LaunchContext<'_>) -> CliResult<LaunchPlan> {
        let program = if let Ok(override_bin) = std::env::var("FARO_UNREAL_BIN")
            && !override_bin.trim().is_empty()
        {
            std::path::PathBuf::from(override_bin.trim())
        } else {
            resolve_program(self, ctx.dry_run)?
        };
        let (provider, base_url) = choose_unreal_provider(ctx.requested_model, ctx);

        let mut env_set = vec![
            (
                "UNREAL_HARNESS_LLM_PROVIDER".to_string(),
                provider.to_string(),
            ),
            ("UNREAL_HARNESS_LLM_BASE_URL".to_string(), base_url),
            (
                "UNREAL_HARNESS_LLM_API_KEY".to_string(),
                ctx.api_key.to_string(),
            ),
        ];
        if let Some(model) = ctx.requested_model {
            env_set.push(("UNREAL_HARNESS_LLM_MODEL".to_string(), model.to_string()));
        }

        Ok(LaunchPlan {
            program,
            args: ctx.passthrough_args.to_vec(),
            env_set,
            env_remove: Vec::new(),
            generated_files: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::EphemeralDir;

    #[test]
    fn unreal_adapter_uses_pure_env_vars_for_responses_or_messages() {
        let ephemeral = EphemeralDir::create("test-unreal").unwrap();
        let ctx = LaunchContext {
            gateway_url: "http://127.0.0.1:8080",
            api_key: "cg_unreal_key",
            requested_model: Some("claude-sonnet-4-5"),
            bootstrap: None,
            passthrough_args: &[],
            ephemeral: &ephemeral,
            no_ws: false,
            no_telemetry: false,
            dry_run: true,
        };
        let plan = UnrealAdapter.prepare(&ctx).unwrap();
        let env_map: std::collections::HashMap<_, _> = plan.env_set.into_iter().collect();
        assert_eq!(env_map["UNREAL_HARNESS_LLM_PROVIDER"], "anthropic");
        assert_eq!(
            env_map["UNREAL_HARNESS_LLM_BASE_URL"],
            "http://127.0.0.1:8080/v1"
        );
        assert_eq!(env_map["UNREAL_HARNESS_LLM_MODEL"], "claude-sonnet-4-5");
        assert!(plan.generated_files.is_empty());
    }
}
