use serde_json::{Map, Value, json};

use crate::adapters::{AgentAdapter, LaunchContext, resolve_program};
use crate::error::CliResult;
use crate::runner::{EphemeralFilePreview, LaunchPlan};

pub struct KiloAdapter;

impl AgentAdapter for KiloAdapter {
    fn id(&self) -> &'static str {
        "kilo"
    }

    fn display_name(&self) -> &'static str {
        "Kilo Code"
    }

    fn executables(&self) -> &'static [&'static str] {
        &["kilo", "kilocode"]
    }

    fn prepare(&self, ctx: &LaunchContext<'_>) -> CliResult<LaunchPlan> {
        let program = resolve_program(self, ctx.dry_run)?;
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
        if let Some(info) = ctx.bootstrap {
            for m in &info.models {
                if m.protocols
                    .iter()
                    .any(|p| p == "chat_completions" || p == "responses")
                    && !models_map.contains_key(&m.id)
                {
                    models_map.insert(m.id.clone(), json!({ "name": m.id }));
                }
            }
        }
        if models_map.is_empty() {
            models_map.insert("gpt-5.4".to_string(), json!({ "name": "gpt-5.4" }));
        }

        let mut root = Map::new();
        root.insert(
            "provider".to_string(),
            json!({
                "faro": {
                    "npm": "@ai-sdk/openai-compatible",
                    "name": "Faro",
                    "options": {
                        "baseURL": base_v1,
                        "apiKey": "{env:FARO_API_KEY}",
                    },
                    "models": models_map,
                }
            }),
        );
        if let Some(model) = ctx.requested_model {
            root.insert("model".to_string(), Value::String(format!("faro/{model}")));
        }
        if ctx.no_telemetry {
            root.insert(
                "experimental".to_string(),
                json!({ "openTelemetry": false }),
            );
        }

        let config_pretty = serde_json::to_string_pretty(&Value::Object(root))?;
        let config_path = ctx
            .ephemeral
            .write_secret_file("kilo.json", config_pretty.as_bytes())?;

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

        // Support both modern Kilo v7+ (`KILO_CONFIG`) and OpenCode-lineage `@kilocode/cli` v1.x
        // (`OPENCODE_CONFIG`). Clear `*_CONFIG_CONTENT` so file-based `{env:FARO_API_KEY}`
        // interpolation always runs (inline `OPENCODE_CONFIG_CONTENT` skips `{env:...}` in v1.x!).
        let config_path_str = config_path.to_string_lossy().into_owned();
        let mut env_set = vec![
            ("FARO_API_KEY".to_string(), ctx.api_key.to_string()),
            ("KILO_CONFIG".to_string(), config_path_str.clone()),
            ("OPENCODE_CONFIG".to_string(), config_path_str),
        ];
        if ctx.no_telemetry {
            env_set.push(("OPENCODE_DISABLE_MODELS_FETCH".to_string(), "1".to_string()));
            env_set.push(("OPENCODE_DISABLE_AUTOUPDATE".to_string(), "1".to_string()));
            env_set.push(("KILO_DISABLE_SESSION_INGEST".to_string(), "1".to_string()));
            env_set.push(("POSTHOG_API_KEY".to_string(), String::new()));
        }
        Ok(LaunchPlan {
            program,
            args,
            env_set,
            env_remove: vec![
                "KILO_CONFIG_CONTENT".to_string(),
                "OPENCODE_CONFIG_CONTENT".to_string(),
            ],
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
    fn kilo_adapter_uses_kilo_config_and_faro_model_prefix() {
        let ephemeral = EphemeralDir::create("test-kilo").unwrap();
        let ctx = LaunchContext {
            gateway_url: "https://gate.example.com",
            api_key: "cg_kilo_secret",
            requested_model: Some("gpt-5.4"),
            bootstrap: None,
            passthrough_args: &[],
            ephemeral: &ephemeral,
            no_ws: false,
            no_telemetry: false,
            dry_run: true,
        };
        let plan = KiloAdapter.prepare(&ctx).unwrap();
        assert!(plan.env_set.iter().any(|(k, _)| k == "KILO_CONFIG"));
        assert!(plan.env_set.iter().any(|(k, _)| k == "OPENCODE_CONFIG"));
        assert!(plan.env_remove.contains(&"KILO_CONFIG_CONTENT".to_string()));
        assert!(
            plan.env_remove
                .contains(&"OPENCODE_CONFIG_CONTENT".to_string())
        );
        assert!(plan.args.contains(&"faro/gpt-5.4".to_string()));
        assert!(!plan.generated_files[0].content.contains("cg_kilo_secret"));
    }
}
