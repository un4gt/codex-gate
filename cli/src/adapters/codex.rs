use crate::adapters::{AgentAdapter, LaunchContext, resolve_program};
use crate::error::{CliError, CliResult};
use crate::runner::LaunchPlan;

pub struct CodexAdapter;

fn toml_literal(value: &str) -> String {
    // Use TOML single-quoted literal strings so Windows cmd.exe wrappers (`codex.cmd`)
    // never strip double quotes from `-c` overrides.
    if !value.contains('\'') {
        format!("'{value}'")
    } else {
        let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    }
}

impl AgentAdapter for CodexAdapter {
    fn id(&self) -> &'static str {
        "codex"
    }

    fn display_name(&self) -> &'static str {
        "Codex CLI"
    }

    fn executables(&self) -> &'static [&'static str] {
        &["codex"]
    }

    fn prepare(&self, ctx: &LaunchContext<'_>) -> CliResult<LaunchPlan> {
        let program = resolve_program(self, ctx.dry_run)?;
        let base = ctx.gateway_url.trim().trim_end_matches('/');
        let base_v1 = if base.ends_with("/v1") {
            base.to_string()
        } else {
            format!("{base}/v1")
        };
        let catalog_url = format!("{base_v1}/models");
        let supports_ws = if ctx.no_ws { "false" } else { "true" };

        let mut args = vec![
            "-c".to_string(),
            "model_provider='faro'".to_string(),
            "-c".to_string(),
            "model_providers.faro.name='Faro'".to_string(),
            "-c".to_string(),
            format!("model_providers.faro.base_url={}", toml_literal(&base_v1)),
            "-c".to_string(),
            format!(
                "model_providers.faro.model_catalog_url={}",
                toml_literal(&catalog_url)
            ),
            "-c".to_string(),
            "model_providers.faro.wire_api='responses'".to_string(),
            "-c".to_string(),
            format!("model_providers.faro.supports_websockets={supports_ws}"),
            "-c".to_string(),
            "features.api_key_model_discovery=true".to_string(),
        ];

        let config_path = crate::setup::resolve_target_config_path("codex")?;
        let config = if config_path.try_exists()? {
            std::fs::read_to_string(&config_path)?
                .parse::<toml_edit::DocumentMut>()
                .map_err(|err| CliError::new(format!("invalid Codex config: {err}")))?
        } else {
            toml_edit::DocumentMut::new()
        };
        if crate::codex_catalog::has_invalid_astra_effort(&config, ctx.requested_model) {
            args.extend(["-c".into(), "model_reasoning_effort='low'".into()]);
        }
        let provider = config
            .get("model_providers")
            .and_then(|providers| providers.get("faro"));
        if provider.is_some_and(|p| p.get("auth").is_some()) {
            if provider.is_some_and(|p| p.get("env_key").is_some()) {
                return Err(CliError::new(
                    "conflicting Faro credentials in Codex config. Re-run `faro setup codex` to repair it.",
                ));
            }
            // Use this invocation's credential even if setup was for a different profile.
            let helper = std::env::current_exe()?;
            args.extend([
                "-c".into(),
                format!(
                    "model_providers.faro.auth.command={}",
                    toml_literal(&helper.to_string_lossy())
                ),
                "-c".into(),
                format!(
                    "model_providers.faro.auth.args=['--gateway',{},'auth','token']",
                    toml_literal(base)
                ),
            ]);
        } else {
            args.extend([
                "-c".into(),
                "model_providers.faro.env_key='FARO_API_KEY'".into(),
            ]);
        }
        if let Some(bootstrap) = ctx.bootstrap
            && let Some(catalog) =
                crate::codex_catalog::prepare(&base_v1, ctx.api_key, bootstrap, Some(&program))?
        {
            let file = ctx
                .ephemeral
                .write_secret_file("codex-catalog.json", &catalog)?;
            args.extend([
                "-c".into(),
                format!(
                    "model_catalog_json={}",
                    toml_literal(&file.to_string_lossy())
                ),
            ]);
        }

        if ctx.no_telemetry {
            args.push("-c".to_string());
            args.push("check_for_update_on_startup=false".to_string());
            args.push("-c".to_string());
            args.push("analytics.enabled=false".to_string());
        }

        if let Some(model) = ctx.requested_model {
            args.push("-m".to_string());
            args.push(model.to_string());
        }
        args.extend(ctx.passthrough_args.iter().cloned());

        Ok(LaunchPlan {
            program,
            args,
            env_set: vec![("FARO_API_KEY".to_string(), ctx.api_key.to_string())],
            env_remove: vec!["OPENAI_BASE_URL".to_string()],
            generated_files: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::EphemeralDir;

    #[test]
    fn codex_adapter_uses_toml_single_quotes_and_keeps_key_in_env() {
        let ephemeral = EphemeralDir::create("test-codex").unwrap();
        let ctx = LaunchContext {
            gateway_url: "http://127.0.0.1:8080/",
            api_key: "cg_codex_secret",
            requested_model: Some("gpt-main"),
            bootstrap: None,
            passthrough_args: &["--full-auto".to_string()],
            ephemeral: &ephemeral,
            no_ws: true,
            no_telemetry: false,
            dry_run: true,
        };
        let plan = CodexAdapter.prepare(&ctx).unwrap();
        assert!(!plan.args.iter().any(|a| a.contains("cg_codex_secret")));
        assert!(plan.args.contains(&"model_provider='faro'".to_string()));
        assert!(
            plan.args
                .contains(&"model_providers.faro.base_url='http://127.0.0.1:8080/v1'".to_string())
        );
        assert!(plan.args.contains(
            &"model_providers.faro.model_catalog_url='http://127.0.0.1:8080/v1/models'".to_string()
        ));
        assert!(
            plan.args
                .contains(&"model_providers.faro.supports_websockets=false".to_string())
        );
        assert!(plan.args.contains(&"--full-auto".to_string()));
        assert_eq!(
            plan.env_set,
            vec![("FARO_API_KEY".to_string(), "cg_codex_secret".to_string())]
        );
        assert!(plan.env_remove.contains(&"OPENAI_BASE_URL".to_string()));
    }
}
