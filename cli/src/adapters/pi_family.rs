use std::path::PathBuf;

use serde_json::{Value, json};

use crate::adapters::{AgentAdapter, LaunchContext, ModelRoute, model_routes, resolve_program};
use crate::client::BootstrapInfo;
use crate::config::gateway_root;
use crate::error::CliResult;
use crate::runner::{EphemeralFilePreview, LaunchPlan};

pub struct PiAdapter;
pub struct PrimeAgentAdapter;
pub struct OmpAdapter;

const PI_PROTOCOLS: &[&str] = &["chat_completions", "responses", "messages", "gemini"];

pub(super) fn pi_endpoint(root: &str, protocol: &str) -> (&'static str, String) {
    match protocol {
        "responses" => ("openai-responses", format!("{root}/v1")),
        "messages" => ("anthropic-messages", root.to_string()),
        "gemini" => ("google-generative-ai", format!("{root}/v1beta")),
        _ => ("openai-completions", format!("{root}/v1")),
    }
}

pub fn pi_provider(gateway_url: &str, routes: &[ModelRoute<'_>], api_key: &str) -> Value {
    let root = gateway_root(gateway_url);
    let entries: Vec<_> = routes
        .iter()
        .map(|route| {
            let (api, base_url) = pi_endpoint(root, route.protocol);
            let mut entry = json!({
                "id": route.id,
                "name": route.id,
                "api": api,
                "baseUrl": base_url,
                "reasoning": true,
                "input": ["text", "image"],
                "contextWindow": 200000,
                "maxTokens": 32768,
            });
            if route.id == "gpt-6.3-astra" && route.protocol == "responses" {
                entry["thinkingLevelMap"] = json!({
                    "off": null, "minimal": null, "xhigh": "xhigh", "max": "max"
                });
            }
            entry
        })
        .collect();
    json!({
        "baseUrl": format!("{root}/v1"),
        "apiKey": api_key,
        "authHeader": true,
        "models": entries,
    })
}

pub fn pi_routes<'a>(
    bootstrap: Option<&'a BootstrapInfo>,
    requested: Option<&'a str>,
) -> CliResult<Vec<ModelRoute<'a>>> {
    model_routes(bootstrap, requested, PI_PROTOCOLS, "gpt-5.4")
}

fn build_omp_models_yml(gateway_url: &str, routes: &[ModelRoute<'_>]) -> CliResult<String> {
    let root = gateway_root(gateway_url);
    let mut out = String::from("providers:\n  faro:\n");
    let base_v1 = serde_json::to_string(&format!("{root}/v1"))?;
    out.push_str(&format!("    baseUrl: {base_v1}\n"));
    out.push_str("    api: openai-completions\n");
    out.push_str("    apiKey: FARO_API_KEY\n");
    out.push_str("    authHeader: true\n");
    out.push_str("    models:\n");
    for route in routes {
        let (api, base_url) = pi_endpoint(root, route.protocol);
        let id = serde_json::to_string(route.id)?;
        let url = serde_json::to_string(&base_url)?;
        out.push_str(&format!("      - id: {id}\n"));
        out.push_str(&format!("        name: {id}\n"));
        out.push_str(&format!("        api: {api}\n"));
        out.push_str(&format!("        baseUrl: {url}\n"));
        out.push_str("        contextWindow: 200000\n");
        out.push_str("        maxTokens: 16384\n");
        out.push_str("        input:\n");
        out.push_str("          - text\n");
    }
    Ok(out)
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
        let models = pi_routes(ctx.bootstrap, ctx.requested_model)?;
        let provider = pi_provider(ctx.gateway_url, &models, "$FARO_API_KEY");
        let models_json =
            serde_json::to_string_pretty(&json!({ "providers": { "faro": provider } }))?;
        let models_path = ctx
            .ephemeral
            .write_secret_file("models.json", models_json.as_bytes())?;

        let mut args = vec![
            "--agent-dir".to_string(),
            ctx.ephemeral.path().to_string_lossy().into_owned(),
            "--provider".to_string(),
            "faro".to_string(),
            "--model".to_string(),
            models[0].id.to_string(),
        ];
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
        let models = pi_routes(ctx.bootstrap, ctx.requested_model)?;
        let provider = pi_provider(ctx.gateway_url, &models, "$FARO_API_KEY");
        let models_json =
            serde_json::to_string_pretty(&json!({ "providers": { "faro": provider } }))?;
        let models_path = ctx
            .ephemeral
            .write_secret_file("models.json", models_json.as_bytes())?;
        let daemon_socket = ctx.ephemeral.path().join("pa-daemon.sock");

        let mut args = vec![
            "--provider".to_string(),
            "faro".to_string(),
            "--model".to_string(),
            models[0].id.to_string(),
        ];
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
        let models = pi_routes(ctx.bootstrap, ctx.requested_model)?;
        let models_yml = build_omp_models_yml(ctx.gateway_url, &models)?;
        let models_path = ctx
            .ephemeral
            .write_secret_file("models.yml", models_yml.as_bytes())?;

        let mut args = vec!["--model".to_string(), format!("faro/{}", models[0].id)];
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
