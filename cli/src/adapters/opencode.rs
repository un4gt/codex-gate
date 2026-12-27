use std::path::Path;

use serde_json::{Map, Value, json};

use crate::adapters::{AgentAdapter, LaunchContext, resolve_program};
use crate::doctor::probe_version;
use crate::error::CliResult;
use crate::runner::{EphemeralFilePreview, LaunchPlan};

pub struct OpenCodeAdapter;

fn detect_opencode_major(program: &Path) -> u32 {
    if let Ok(raw) = std::env::var("FARO_OPENCODE_MAJOR")
        && let Ok(parsed) = raw.trim().parse::<u32>()
    {
        return parsed;
    }
    let Some(version_line) = probe_version(program) else {
        return 1;
    };
    parse_major_version(&version_line).unwrap_or(1)
}

fn parse_major_version(line: &str) -> Option<u32> {
    for token in line.split_whitespace() {
        let trimmed = token.trim_start_matches('v');
        let mut parts = trimmed.split('.');
        if let (Some(major_str), Some(minor_str)) = (parts.next(), parts.next())
            && let (Ok(major), Ok(_)) = (major_str.parse::<u32>(), minor_str.parse::<u32>())
        {
            return Some(major);
        }
    }
    None
}

// Kilo and OpenCode 1 use the same AI SDK config. OpenCode 2 needs
// `providers` (plural) and a package for the protocol of each model.
pub(super) fn provider_config(ctx: &LaunchContext<'_>, v2: bool) -> CliResult<Value> {
    let protocols: &[&str] = if v2 {
        &["chat_completions", "responses", "messages", "gemini"]
    } else {
        &["chat_completions", "responses", "messages"]
    };
    let routes = super::model_routes(ctx.bootstrap, ctx.requested_model, protocols, "gpt-5.4")?;
    let root = crate::config::gateway_root(ctx.gateway_url);
    let mut models = Map::new();
    for route in &routes {
        let mut model = json!({ "name": route.id });
        let package = match route.protocol {
            "responses" => "openai",
            "messages" => "anthropic",
            "gemini" => "google",
            _ => "openai-compatible",
        };
        if v2 {
            model["package"] = json!(format!("@opencode/ai/providers/{package}"));
            if route.protocol == "gemini" {
                model["settings"] = json!({ "baseURL": format!("{root}/v1beta") });
            }
        } else if package != "openai-compatible" {
            model["provider"] = json!({ "npm": format!("@ai-sdk/{package}") });
        }
        models.insert(route.id.to_string(), model);
    }
    let options = json!({
        "baseURL": format!("{root}/v1"),
        "apiKey": "{env:FARO_API_KEY}",
    });
    let mut config = if v2 {
        json!({
            "providers": {
                "faro": {
                    "name": "Faro",
                    "package": "@opencode/ai/providers/openai-compatible",
                    "settings": options,
                    "models": models,
                }
            }
        })
    } else {
        json!({
            "provider": {
                "faro": {
                    "name": "Faro",
                    "npm": "@ai-sdk/openai-compatible",
                    "options": options,
                    "models": models,
                }
            }
        })
    };
    if ctx.requested_model.is_some() || ctx.bootstrap.is_some() {
        config["model"] = json!(format!("faro/{}", routes[0].id));
    }
    Ok(config)
}

pub(super) fn launch_args(ctx: &LaunchContext<'_>, v2: bool) -> Vec<String> {
    let mut args = ctx.passthrough_args.to_vec();
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        match arg.as_str() {
            "--" => break,
            "--server" | "--session" | "-s" | "--prompt" | "-p" | "--log-level"
            | "--completions" | "--agent" | "--model" | "-m" => index += 2,
            flag if flag.starts_with('-') => index += 1,
            _ => break,
        }
    }
    let command = args.get(index).map(String::as_str);
    let session = matches!(command, Some("run" | "mini"));
    let tui = !session && command.is_none_or(|arg| arg == "--" || Path::new(arg).is_dir());
    let insert_at = if tui { 0 } else { index + 1 };
    let flags = || args.iter().take_while(|arg| arg.as_str() != "--");
    let mut extra = Vec::new();
    if (session || (tui && !v2))
        && let Some(model) = ctx.requested_model
        && !flags().any(|arg| {
            matches!(arg.as_str(), "-m" | "--model")
                || arg.starts_with("--model=")
                || arg.starts_with("-m=")
        })
    {
        extra.extend(["-m".to_string(), format!("faro/{model}")]);
    }
    // A shared OpenCode 2 server may already be running with unrelated credentials.
    if v2
        && (session || tui || command == Some("models"))
        && !flags().any(|arg| {
            matches!(arg.as_str(), "--standalone" | "--server") || arg.starts_with("--server=")
        })
    {
        extra.push("--standalone".into());
    }
    if !extra.is_empty() {
        args.splice(insert_at..insert_at, extra);
    }
    args
}

impl AgentAdapter for OpenCodeAdapter {
    fn id(&self) -> &'static str {
        "opencode"
    }

    fn display_name(&self) -> &'static str {
        "OpenCode"
    }

    fn executables(&self) -> &'static [&'static str] {
        &["opencode"]
    }

    fn prepare(&self, ctx: &LaunchContext<'_>) -> CliResult<LaunchPlan> {
        let program = resolve_program(self, ctx.dry_run)?;
        let major = detect_opencode_major(&program);

        let config = provider_config(ctx, major >= 2)?;
        let config_pretty = serde_json::to_string_pretty(&config)?;
        let config_path = ctx
            .ephemeral
            .write_secret_file("opencode.json", config_pretty.as_bytes())?;

        let mut env_set = vec![
            ("FARO_API_KEY".to_string(), ctx.api_key.to_string()),
            (
                "OPENCODE_CONFIG".to_string(),
                config_path.to_string_lossy().into_owned(),
            ),
        ];
        let mut env_remove = vec!["OPENCODE_CONFIG_CONTENT".to_string()];
        if major >= 2 {
            env_set.push((
                "OPENCODE_CLI_CONFIG_CONTENT".to_string(),
                serde_json::to_string(&config)?,
            ));
        } else {
            env_remove.push("OPENCODE_CLI_CONFIG_CONTENT".to_string());
        }
        if ctx.no_telemetry {
            env_set.push(("OPENCODE_DISABLE_MODELS_FETCH".to_string(), "1".to_string()));
            env_set.push(("OPENCODE_DISABLE_AUTOUPDATE".to_string(), "1".to_string()));
        }

        let args = launch_args(ctx, major >= 2);

        Ok(LaunchPlan {
            program,
            args,
            env_set,
            env_remove,
            generated_files: vec![EphemeralFilePreview {
                path: config_path,
                content: config_pretty,
            }],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::EphemeralDir;

    #[test]
    fn parses_opencode_major_versions() {
        assert_eq!(parse_major_version("1.4.6"), Some(1));
        assert_eq!(parse_major_version("opencode v2.0.3"), Some(2));
        assert_eq!(parse_major_version("unknown"), None);
    }

    #[test]
    fn opencode_adapter_references_env_key_without_leaking_secret() {
        let ephemeral = EphemeralDir::create("test-opencode").unwrap();
        let ctx = LaunchContext {
            gateway_url: "https://gate.example.com",
            api_key: "cg_opencode_secret",
            requested_model: Some("gpt-5.4"),
            bootstrap: None,
            passthrough_args: &[],
            ephemeral: &ephemeral,
            no_ws: false,
            no_telemetry: false,
            dry_run: true,
        };
        let plan = OpenCodeAdapter.prepare(&ctx).unwrap();
        assert!(
            !plan.generated_files[0]
                .content
                .contains("cg_opencode_secret")
        );
        assert!(
            plan.generated_files[0]
                .content
                .contains("{env:FARO_API_KEY}")
        );
        let config: Value = serde_json::from_str(&plan.generated_files[0].content).unwrap();
        assert_eq!(config["model"], "faro/gpt-5.4");
        assert_eq!(launch_args(&ctx, true), ["--standalone"]);
        assert_eq!(launch_args(&ctx, false), ["-m", "faro/gpt-5.4"]);
    }
}
