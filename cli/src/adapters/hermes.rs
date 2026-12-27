use crate::adapters::{AgentAdapter, LaunchContext, model_routes, resolve_program};
use crate::error::CliResult;
use crate::runner::LaunchPlan;

pub struct HermesAdapter;

impl AgentAdapter for HermesAdapter {
    fn id(&self) -> &'static str {
        "hermes"
    }

    fn display_name(&self) -> &'static str {
        "Hermes Agent"
    }

    fn executables(&self) -> &'static [&'static str] {
        &["hermes"]
    }

    fn prepare(&self, ctx: &LaunchContext<'_>) -> CliResult<LaunchPlan> {
        let program = resolve_program(self, ctx.dry_run)?;
        let base_v1 = format!("{}/v1", crate::config::gateway_root(ctx.gateway_url));
        let models = model_routes(
            ctx.bootstrap,
            ctx.requested_model,
            &["chat_completions"],
            "gpt-5.4",
        )?;

        // Note: Hermes aliases `--provider openai` to OpenRouter internally (`hermes_cli/providers.py`).
        // Always pass `--provider custom` with OPENAI_BASE_URL + OPENAI_API_KEY so traffic routes
        // cleanly to Faro without touching ~/.hermes/.env.
        let mut args = Vec::new();
        let rest: &[String] = match ctx.passthrough_args.first().map(String::as_str) {
            Some("chat") => {
                args.push("chat".to_string());
                &ctx.passthrough_args[1..]
            }
            _ => ctx.passthrough_args,
        };
        args.push("--provider".to_string());
        args.push("custom".to_string());
        if let Some(model) = ctx
            .requested_model
            .or_else(|| ctx.bootstrap.map(|_| models[0].id))
        {
            args.push("--model".to_string());
            args.push(model.to_string());
        }
        args.extend(rest.iter().cloned());

        Ok(LaunchPlan {
            program,
            args,
            env_set: vec![
                ("CUSTOM_BASE_URL".to_string(), base_v1.clone()),
                ("OPENAI_BASE_URL".to_string(), base_v1),
                ("OPENAI_API_KEY".to_string(), ctx.api_key.to_string()),
                ("FARO_API_KEY".to_string(), ctx.api_key.to_string()),
            ],
            env_remove: vec!["OPENROUTER_API_KEY".to_string()],
            generated_files: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::EphemeralDir;

    #[test]
    fn hermes_adapter_uses_custom_provider_and_clears_openrouter_key() {
        let ephemeral = EphemeralDir::create("test-hermes").unwrap();
        let ctx = LaunchContext {
            gateway_url: "http://127.0.0.1:8080",
            api_key: "cg_hermes_key",
            requested_model: Some("gpt-5.4"),
            bootstrap: None,
            passthrough_args: &["chat".to_string()],
            ephemeral: &ephemeral,
            no_ws: false,
            no_telemetry: false,
            dry_run: true,
        };
        let plan = HermesAdapter.prepare(&ctx).unwrap();
        assert_eq!(plan.args[0], "chat");
        assert_eq!(plan.args[1], "--provider");
        assert_eq!(plan.args[2], "custom");
        assert!(plan.args.contains(&"gpt-5.4".to_string()));
        assert!(plan.env_remove.contains(&"OPENROUTER_API_KEY".to_string()));
    }
}
