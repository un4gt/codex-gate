use std::path::PathBuf;

use serde_json::json;

use crate::adapters::{AgentAdapter, LaunchContext, resolve_program};
use crate::error::CliResult;
use crate::runner::{EphemeralFilePreview, LaunchPlan};

pub struct PiAdapter;
pub struct PrimeAgentAdapter;
pub struct OmpAdapter;

fn collect_pi_models(ctx: &LaunchContext<'_>) -> Vec<String> {
    let mut models = Vec::new();
    if let Some(requested) = ctx.requested_model {
        models.push(requested.to_string());
    }
    if let Some(info) = ctx.bootstrap {
        for m in &info.models {
            if m.protocols
                .iter()
                .any(|p| p == "chat_completions" || p == "responses")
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

fn gateway_v1(gateway_url: &str) -> String {
    let base = gateway_url.trim().trim_end_matches('/');
    if base.ends_with("/v1") {
        base.to_string()
    } else {
        format!("{base}/v1")
    }
}

fn build_pi_models_json(base_v1: &str, models: &[String]) -> serde_json::Value {
    let entries: Vec<_> = models
        .iter()
        .map(|id| {
            json!({
                "id": id,
                "name": id,
                "reasoning": true,
                "input": ["text"],
                "contextWindow": 200000,
                "maxTokens": 16384,
            })
        })
        .collect();
    json!({
        "providers": {
            "faro": {
                "baseUrl": base_v1,
                "api": "openai-completions",
                "apiKey": "$FARO_API_KEY",
                "authHeader": true,
                "models": entries,
            }
        }
    })
}

fn build_omp_models_yml(base_v1: &str, models: &[String]) -> String {
    let mut out = String::new();
    out.push_str("providers:\n");
    out.push_str("  faro:\n");
    out.push_str(&format!("    baseUrl: \"{}\"\n", base_v1));
    out.push_str("    api: openai-completions\n");
    out.push_str("    apiKey: FARO_API_KEY\n");
    out.push_str("    authHeader: true\n");
    out.push_str("    models:\n");
    for id in models {
        let escaped = id.replace('"', "\\\"");
        out.push_str(&format!("      - id: \"{escaped}\"\n"));
        out.push_str(&format!("        name: \"{escaped}\"\n"));
        out.push_str("        api: openai-completions\n");
        out.push_str("        contextWindow: 200000\n");
        out.push_str("        maxTokens: 16384\n");
        out.push_str("        input:\n");
        out.push_str("          - text\n");
    }
    out
}

fn user_sessions_dir(rel_parts: &[&str]) -> Option<PathBuf> {
    let mut dir = dirs::home_dir()?;
    for part in rel_parts {
        dir.push(part);
    }
    Some(dir)
}

impl AgentAdapter for PiAdapter {
    fn id(&self) -> &'static str {
        "pi"
    }

    fn display_name(&self) -> &'static str {
        "Pi"
    }

    fn executables(&self) -> &'static [&'static str] {
        &["pi"]
    }

    fn prepare(&self, ctx: &LaunchContext<'_>) -> CliResult<LaunchPlan> {
        let program = resolve_program(self, ctx.dry_run)?;
        let base_v1 = gateway_v1(ctx.gateway_url);
        let models = collect_pi_models(ctx);
        let models_json = serde_json::to_string_pretty(&build_pi_models_json(&base_v1, &models))?;
        let models_path = ctx
            .ephemeral
            .write_secret_file("models.json", models_json.as_bytes())?;

        let mut args = vec![
            "--agent-dir".to_string(),
            ctx.ephemeral.path().to_string_lossy().into_owned(),
            "--provider".to_string(),
            "faro".to_string(),
        ];
        if let Some(model) = ctx.requested_model {
            args.push("--model".to_string());
            args.push(model.to_string());
        }
        if let Some(sessions) = user_sessions_dir(&[".pi", "agent", "sessions"]) {
            args.push("--session-dir".to_string());
            args.push(sessions.to_string_lossy().into_owned());
        }
        args.extend(ctx.passthrough_args.iter().cloned());

        Ok(LaunchPlan {
            program,
            args,
            env_set: vec![
                ("FARO_API_KEY".to_string(), ctx.api_key.to_string()),
                ("PI_OFFLINE".to_string(), "1".to_string()),
            ],
            env_remove: Vec::new(),
            generated_files: vec![EphemeralFilePreview {
                path: models_path,
                content: models_json,
            }],
        })
    }
}

impl AgentAdapter for PrimeAgentAdapter {
    fn id(&self) -> &'static str {
        "prime-agent"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["prime"]
    }

    fn display_name(&self) -> &'static str {
        "Prime Agent"
    }

    fn executables(&self) -> &'static [&'static str] {
        &["prime-agent"]
    }

    fn prepare(&self, ctx: &LaunchContext<'_>) -> CliResult<LaunchPlan> {
        let program = resolve_program(self, ctx.dry_run)?;
        let base_v1 = gateway_v1(ctx.gateway_url);
        let models = collect_pi_models(ctx);
        let models_json = serde_json::to_string_pretty(&build_pi_models_json(&base_v1, &models))?;
        let models_path = ctx
            .ephemeral
            .write_secret_file("models.json", models_json.as_bytes())?;
        let daemon_socket = ctx.ephemeral.path().join("pa-daemon.sock");

        let mut args = vec!["--provider".to_string(), "faro".to_string()];
        if let Some(model) = ctx.requested_model {
            args.push("--model".to_string());
            args.push(model.to_string());
        }
        if let Some(sessions) = user_sessions_dir(&[".prime", "agent", "sessions"]) {
            args.push("--session-dir".to_string());
            args.push(sessions.to_string_lossy().into_owned());
        }
        args.extend(ctx.passthrough_args.iter().cloned());

        Ok(LaunchPlan {
            program,
            args,
            env_set: vec![
                ("FARO_API_KEY".to_string(), ctx.api_key.to_string()),
                (
                    "PRIME_AGENT_CODING_AGENT_DIR".to_string(),
                    ctx.ephemeral.path().to_string_lossy().into_owned(),
                ),
                (
                    "PRIME_AGENT_DAEMON_SOCKET".to_string(),
                    daemon_socket.to_string_lossy().into_owned(),
                ),
                ("PI_OFFLINE".to_string(), "1".to_string()),
            ],
            env_remove: Vec::new(),
            generated_files: vec![EphemeralFilePreview {
                path: models_path,
                content: models_json,
            }],
        })
    }
}

impl AgentAdapter for OmpAdapter {
    fn id(&self) -> &'static str {
        "omp"
    }

    fn display_name(&self) -> &'static str {
        "Oh My Pi (omp)"
    }

    fn executables(&self) -> &'static [&'static str] {
        &["omp"]
    }

    fn prepare(&self, ctx: &LaunchContext<'_>) -> CliResult<LaunchPlan> {
        let program = resolve_program(self, ctx.dry_run)?;
        let base_v1 = gateway_v1(ctx.gateway_url);
        let models = collect_pi_models(ctx);
        let models_yml = build_omp_models_yml(&base_v1, &models);
        let models_path = ctx
            .ephemeral
            .write_secret_file("models.yml", models_yml.as_bytes())?;

        let mut args = Vec::new();
        if let Some(model) = ctx.requested_model {
            args.push("--model".to_string());
            args.push(format!("faro/{model}"));
        }
        if let Some(sessions) = user_sessions_dir(&[".omp", "agent", "sessions"]) {
            args.push("--session-dir".to_string());
            args.push(sessions.to_string_lossy().into_owned());
        }
        args.extend(ctx.passthrough_args.iter().cloned());

        Ok(LaunchPlan {
            program,
            args,
            env_set: vec![
                ("FARO_API_KEY".to_string(), ctx.api_key.to_string()),
                (
                    "PI_CODING_AGENT_DIR".to_string(),
                    ctx.ephemeral.path().to_string_lossy().into_owned(),
                ),
                ("OMP_SKIP_SETUP".to_string(), "1".to_string()),
            ],
            env_remove: vec!["OMP_PROFILE".to_string()],
            generated_files: vec![EphemeralFilePreview {
                path: models_path,
                content: models_yml,
            }],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::EphemeralDir;

    #[test]
    fn pi_prime_and_omp_adapters_isolate_agent_dir_without_raw_key_on_disk() {
        let e1 = EphemeralDir::create("test-pi").unwrap();
        let ctx = LaunchContext {
            gateway_url: "http://127.0.0.1:8080",
            api_key: "cg_pi_secret",
            requested_model: Some("gpt-5.4"),
            bootstrap: None,
            passthrough_args: &[],
            ephemeral: &e1,
            no_ws: false,
            no_telemetry: false,
            dry_run: true,
        };
        let pi_plan = PiAdapter.prepare(&ctx).unwrap();
        assert!(pi_plan.args.contains(&"--agent-dir".to_string()));
        assert!(!pi_plan.generated_files[0].content.contains("cg_pi_secret"));
        assert!(pi_plan.generated_files[0].content.contains("$FARO_API_KEY"));

        let prime_plan = PrimeAgentAdapter.prepare(&ctx).unwrap();
        assert!(
            prime_plan
                .env_set
                .iter()
                .any(|(k, _)| k == "PRIME_AGENT_CODING_AGENT_DIR")
        );
        assert!(
            prime_plan
                .env_set
                .iter()
                .any(|(k, _)| k == "PRIME_AGENT_DAEMON_SOCKET")
        );

        let omp_plan = OmpAdapter.prepare(&ctx).unwrap();
        assert!(
            omp_plan
                .env_set
                .iter()
                .any(|(k, v)| k == "OMP_SKIP_SETUP" && v == "1")
        );
        assert!(omp_plan.args.contains(&"faro/gpt-5.4".to_string()));
        assert!(omp_plan.generated_files[0].path.ends_with("models.yml"));
        assert!(!omp_plan.generated_files[0].content.contains("cg_pi_secret"));
    }
}
