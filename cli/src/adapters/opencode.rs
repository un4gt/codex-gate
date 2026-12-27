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

        let base = ctx.gateway_url.trim().trim_end_matches('/');
        let base_v1 = if base.ends_with("/v1") {
            base.to_string()
        } else {
            format!("{base}/v1")
        };

        let mut models_map = Map::new();
        if let Some(requested) = ctx.requested_model {
            models_map.insert(requested.to_string(), json!({ "name": requested }));
        }
        if let Some(bootstrap) = ctx.bootstrap {
            for model in &bootstrap.models {
                if model
                    .protocols
                    .iter()
                    .any(|p| p == "chat_completions" || p == "responses")
                    && !models_map.contains_key(&model.id)
                {
                    models_map.insert(model.id.clone(), json!({ "name": model.id }));
                }
            }
        }
        if models_map.is_empty() {
            models_map.insert("default".to_string(), json!({ "name": "default" }));
        }

        let provider_entry = if major >= 2 {
            json!({
                "package": "@opencode/ai/providers/openai-compatible",
                "name": "Faro",
                "settings": {
                    "baseURL": base_v1,
                    "apiKey": "{env:FARO_API_KEY}",
                },
                "models": models_map,
            })
        } else {
            json!({
                "npm": "@ai-sdk/openai-compatible",
                "name": "Faro",
                "options": {
                    "baseURL": base_v1,
                    "apiKey": "{env:FARO_API_KEY}",
                },
                "models": models_map,
            })
        };

        let mut root = Map::new();
        root.insert("provider".to_string(), json!({ "faro": provider_entry }));
        if let Some(model) = ctx.requested_model {
            root.insert("model".to_string(), Value::String(format!("faro/{model}")));
        }

        let config_pretty = serde_json::to_string_pretty(&Value::Object(root.clone()))?;
        let config_compact = serde_json::to_string(&Value::Object(root))?;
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
        let mut env_remove = Vec::new();
        if major >= 2 {
            env_set.push(("OPENCODE_CLI_CONFIG_CONTENT".to_string(), config_compact));
        } else {
            env_remove.push("OPENCODE_CONFIG_CONTENT".to_string());
        }
        if ctx.no_telemetry {
            env_set.push(("OPENCODE_DISABLE_MODELS_FETCH".to_string(), "1".to_string()));
            env_set.push(("OPENCODE_DISABLE_AUTOUPDATE".to_string(), "1".to_string()));
        }

        let mut args = Vec::new();
        match ctx.passthrough_args.first().map(String::as_str) {
            Some("run") => {
                args.push("run".to_string());
                if let Some(model) = ctx.requested_model {
                    args.push("-m".to_string());
                    args.push(format!("faro/{model}"));
                }
                args.extend(ctx.passthrough_args.iter().skip(1).cloned());
            }
            Some("debug") => {
                args.extend(ctx.passthrough_args.iter().cloned());
            }
            _ => {
                if let Some(model) = ctx.requested_model {
                    args.push("-m".to_string());
                    args.push(format!("faro/{model}"));
                }
                args.extend(ctx.passthrough_args.iter().cloned());
            }
        }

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
        assert!(plan.args.contains(&"faro/gpt-5.4".to_string()));
    }
}
