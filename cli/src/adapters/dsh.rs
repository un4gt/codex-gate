use super::pi_family::{pi_endpoint, pi_routes};
use crate::adapters::{AgentAdapter, LaunchContext, resolve_program};
use crate::client::BootstrapInfo;
use crate::error::CliResult;
use crate::runner::{EphemeralFilePreview, LaunchPlan};

pub struct DshAdapter;

/// DSH binds a single API and URL to a provider, so each wire protocol needs its own row.
pub fn render_dsh_provider_patch_yaml(
    gateway_url: &str,
    requested_model: Option<&str>,
    bootstrap: Option<&BootstrapInfo>,
) -> CliResult<String> {
    let routes = pi_routes(bootstrap, requested_model)?;
    let root = crate::config::gateway_root(gateway_url);
    let mut out = String::new();
    let mut protocols = Vec::new();
    for route in &routes {
        if !protocols.contains(&route.protocol) {
            protocols.push(route.protocol);
        }
    }
    for protocol in protocols {
        let (api, base_url) = pi_endpoint(root, protocol);
        let provider = if protocol == "chat_completions" {
            "faro".to_string()
        } else {
            format!("faro-{protocol}")
        };
        out.push_str(&format!("- id: llm-pi-ai-{provider}\n"));
        out.push_str("  name: '@deepseek-ai/dsh-llm-pi-ai/provider'\n");
        out.push_str("  config:\n");
        out.push_str(&format!("    provider: {provider}\n"));
        out.push_str(&format!("    displayName: Faro ({protocol})\n"));
        out.push_str("    apiKeyEnv: FARO_API_KEY\n");
        out.push_str(&format!("    api: {api}\n"));
        out.push_str(&format!(
            "    baseURL: {}\n",
            serde_json::to_string(&base_url)?
        ));
        out.push_str("    models:\n");
        for model in routes.iter().filter(|model| model.protocol == protocol) {
            let id = serde_json::to_string(model.id)?;
            out.push_str(&format!("      - id: {id}\n"));
            out.push_str(&format!("        name: {id}\n"));
            out.push_str("        contextWindow: 200000\n");
            out.push_str("        maxTokens: 32768\n");
        }
    }
    Ok(out)
}

impl AgentAdapter for DshAdapter {
    fn id(&self) -> &'static str {
        "dsh"
    }

    fn display_name(&self) -> &'static str {
        "DeepSeek Harness"
    }

    fn executables(&self) -> &'static [&'static str] {
        &["dsh"]
    }

    fn prepare(&self, ctx: &LaunchContext<'_>) -> CliResult<LaunchPlan> {
        let program = resolve_program(self, ctx.dry_run)?;
        let patch_yaml =
            render_dsh_provider_patch_yaml(ctx.gateway_url, ctx.requested_model, ctx.bootstrap)?;
        let patch_path = ctx
            .ephemeral
            .write_secret_file("dsh-faro.patch.yml", patch_yaml.as_bytes())?;

        // DeepSeek Harness launcher flags (`--patch`, `--profile`) MUST precede app/task args.
        let mut args = vec![
            "--patch".to_string(),
            patch_path.to_string_lossy().into_owned(),
        ];
        args.extend(ctx.passthrough_args.iter().cloned());

        Ok(LaunchPlan {
            program,
            args,
            env_set: vec![("FARO_API_KEY".to_string(), ctx.api_key.to_string())],
            env_remove: Vec::new(),
            generated_files: vec![EphemeralFilePreview {
                path: patch_path,
                content: patch_yaml,
            }],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::EphemeralDir;

    #[test]
    fn dsh_adapter_places_patch_flag_first_and_keeps_key_in_env() {
        let ephemeral = EphemeralDir::create("test-dsh").unwrap();
        let passthrough = vec![
            "--profile".to_string(),
            "headless".to_string(),
            "hello".to_string(),
        ];
        let ctx = LaunchContext {
            gateway_url: "http://127.0.0.1:8080/",
            api_key: "cg_dsh_secret",
            requested_model: Some("gpt-5.4"),
            bootstrap: None,
            passthrough_args: &passthrough,
            ephemeral: &ephemeral,
            no_ws: false,
            no_telemetry: false,
            dry_run: true,
        };
        let plan = DshAdapter.prepare(&ctx).unwrap();
        assert!(!plan.args.iter().any(|a| a.contains("cg_dsh_secret")));
        assert_eq!(plan.args[0], "--patch");
        assert_eq!(plan.args[2], "--profile");
        assert_eq!(plan.args[3], "headless");
        let yml = &plan.generated_files[0].content;
        assert!(!yml.contains("cg_dsh_secret"));
        assert!(yml.contains("name: '@deepseek-ai/dsh-llm-pi-ai/provider'"));
        assert!(yml.contains("apiKeyEnv: FARO_API_KEY"));
        assert!(yml.contains("baseURL: \"http://127.0.0.1:8080/v1\""));
        assert!(yml.contains("- id: \"gpt-5.4\""));
    }
}
