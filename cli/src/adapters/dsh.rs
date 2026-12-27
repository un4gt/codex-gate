use crate::adapters::{AgentAdapter, LaunchContext, resolve_program};
use crate::client::BootstrapInfo;
use crate::error::CliResult;
use crate::runner::{EphemeralFilePreview, LaunchPlan};

pub struct DshAdapter;

fn select_dsh_protocol(
    gateway_url: &str,
    requested_model: Option<&str>,
    bootstrap: Option<&BootstrapInfo>,
) -> (&'static str, String) {
    let base = gateway_url.trim().trim_end_matches('/');
    let root = base
        .strip_suffix("/v1")
        .unwrap_or(base)
        .trim_end_matches('/');
    let base_v1 = format!("{root}/v1");

    if let Some(model) = requested_model {
        if let Some(info) = bootstrap
            && let Some(found) = info.models.iter().find(|m| m.id == model)
        {
            if found.protocols.iter().any(|p| p == "chat_completions") {
                return ("openai-completions", base_v1);
            }
            if found.protocols.iter().any(|p| p == "responses") {
                return ("openai-responses", base_v1);
            }
            if found.protocols.iter().any(|p| p == "messages") {
                return ("anthropic-messages", root.to_string());
            }
            if found.protocols.iter().any(|p| p == "gemini") {
                return ("google-generative-ai", format!("{root}/v1beta"));
            }
        }
        if model.to_ascii_lowercase().contains("claude") {
            return ("anthropic-messages", root.to_string());
        }
    }

    ("openai-completions", base_v1)
}

fn collect_dsh_models(
    requested_model: Option<&str>,
    bootstrap: Option<&BootstrapInfo>,
) -> Vec<String> {
    let mut models = Vec::new();
    if let Some(requested) = requested_model {
        models.push(requested.to_string());
    }
    if let Some(info) = bootstrap {
        for m in &info.models {
            if m.protocols
                .iter()
                .any(|p| matches!(p.as_str(), "chat_completions" | "responses" | "messages"))
                && !models.iter().any(|existing| existing == &m.id)
            {
                models.push(m.id.clone());
            }
        }
    }
    if models.is_empty() {
        models.push("gpt-5.4".to_string());
    }
    models
}

fn yaml_quote(raw: &str) -> String {
    let escaped = raw.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

/// Renders an official `@deepseek-ai/dsh-llm-pi-ai/provider` composition patch row
/// compatible with both `dsh --patch <file.yml>` and `$DSH_HOME/cordis.patch.yml`.
pub fn render_dsh_provider_patch_yaml(
    gateway_url: &str,
    requested_model: Option<&str>,
    bootstrap: Option<&BootstrapInfo>,
) -> String {
    let (api, base_url) = select_dsh_protocol(gateway_url, requested_model, bootstrap);
    let models = collect_dsh_models(requested_model, bootstrap);

    let mut out = String::new();
    out.push_str("- id: llm-pi-ai-faro\n");
    out.push_str("  name: '@deepseek-ai/dsh-llm-pi-ai/provider'\n");
    out.push_str("  config:\n");
    out.push_str("    provider: faro\n");
    out.push_str("    displayName: Faro\n");
    out.push_str("    apiKeyEnv: FARO_API_KEY\n");
    out.push_str(&format!("    api: {api}\n"));
    out.push_str(&format!("    baseURL: {}\n", yaml_quote(&base_url)));
    out.push_str("    models:\n");
    for id in &models {
        let q = yaml_quote(id);
        out.push_str(&format!("      - id: {q}\n"));
        out.push_str(&format!("        name: {q}\n"));
        out.push_str("        contextWindow: 200000\n");
        out.push_str("        maxTokens: 32768\n");
    }
    out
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
            render_dsh_provider_patch_yaml(ctx.gateway_url, ctx.requested_model, ctx.bootstrap);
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
