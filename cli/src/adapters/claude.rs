use std::fs;
use std::path::Path;

use serde_json::{Map, Value};

use crate::adapters::{AgentAdapter, LaunchContext, resolve_program};
use crate::error::CliResult;
use crate::runner::{EphemeralFilePreview, LaunchPlan};

pub struct ClaudeAdapter;

fn normalize_anthropic_origin(gateway_url: &str) -> String {
    let trimmed = gateway_url.trim().trim_end_matches('/');
    trimmed
        .strip_suffix("/v1")
        .unwrap_or(trimmed)
        .trim_end_matches('/')
        .to_string()
}

fn extract_user_settings(args: &[String]) -> (Option<Value>, Vec<String>) {
    let mut passthrough = Vec::with_capacity(args.len());
    let mut user_settings_raw: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--settings" {
            if let Some(next) = args.get(i + 1) {
                user_settings_raw = Some(next.clone());
                i += 2;
                continue;
            }
        } else if let Some(rest) = arg.strip_prefix("--settings=") {
            user_settings_raw = Some(rest.to_string());
            i += 1;
            continue;
        }
        passthrough.push(arg.clone());
        i += 1;
    }

    let parsed = user_settings_raw.and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.starts_with('{') {
            serde_json::from_str::<Value>(trimmed).ok()
        } else if Path::new(trimmed).is_file() {
            fs::read_to_string(trimmed)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        } else {
            None
        }
    });

    (parsed, passthrough)
}

impl AgentAdapter for ClaudeAdapter {
    fn id(&self) -> &'static str {
        "claude"
    }

    fn display_name(&self) -> &'static str {
        "Claude Code"
    }

    fn executables(&self) -> &'static [&'static str] {
        &["claude"]
    }

    fn prepare(&self, ctx: &LaunchContext<'_>) -> CliResult<LaunchPlan> {
        let program = resolve_program(self, ctx.dry_run)?;
        let origin = normalize_anthropic_origin(ctx.gateway_url);

        let (user_settings, passthrough) = extract_user_settings(ctx.passthrough_args);
        let mut root = match user_settings {
            Some(Value::Object(map)) => map,
            _ => Map::new(),
        };
        let mut env_obj = match root.remove("env") {
            Some(Value::Object(map)) => map,
            _ => Map::new(),
        };

        let mut env_pairs = vec![
            ("ANTHROPIC_BASE_URL".to_string(), origin.clone()),
            ("ANTHROPIC_AUTH_TOKEN".to_string(), ctx.api_key.to_string()),
            ("ANTHROPIC_API_KEY".to_string(), String::new()),
            (
                "CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY".to_string(),
                "1".to_string(),
            ),
            (
                "CLAUDE_CODE_SKIP_FAST_MODE_ORG_CHECK".to_string(),
                "1".to_string(),
            ),
            ("CLAUDE_CODE_USE_BEDROCK".to_string(), String::new()),
            ("CLAUDE_CODE_USE_VERTEX".to_string(), String::new()),
            ("CLAUDE_CODE_USE_FOUNDRY".to_string(), String::new()),
        ];

        if let Some(model) = ctx.requested_model
            && !model.to_ascii_lowercase().contains("claude")
            && !env_obj.contains_key("ENABLE_TOOL_SEARCH")
        {
            env_pairs.push(("ENABLE_TOOL_SEARCH".to_string(), "false".to_string()));
        }
        if ctx.no_telemetry {
            env_pairs.push((
                "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".to_string(),
                "1".to_string(),
            ));
        }

        for (k, v) in &env_pairs {
            env_obj.insert(k.clone(), Value::String(v.clone()));
        }
        root.insert("env".to_string(), Value::Object(env_obj));

        let settings_pretty = serde_json::to_string_pretty(&Value::Object(root))?;
        let settings_path = ctx
            .ephemeral
            .write_secret_file("claude-settings.json", settings_pretty.as_bytes())?;

        let mut args = vec![
            "--settings".to_string(),
            settings_path.to_string_lossy().into_owned(),
        ];
        if let Some(model) = ctx.requested_model {
            args.push("--model".to_string());
            args.push(model.to_string());
        }
        args.extend(passthrough);

        let env_remove = vec![
            "CLAUDE_CODE_USE_BEDROCK".to_string(),
            "CLAUDE_CODE_USE_VERTEX".to_string(),
            "CLAUDE_CODE_USE_FOUNDRY".to_string(),
        ];
        let env_set = env_pairs
            .into_iter()
            .filter(|(k, _)| !env_remove.contains(k))
            .collect();

        Ok(LaunchPlan {
            program,
            args,
            env_set,
            env_remove,
            generated_files: vec![EphemeralFilePreview {
                path: settings_path,
                content: settings_pretty,
            }],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::EphemeralDir;

    #[test]
    fn claude_adapter_writes_ephemeral_settings_without_v1_or_cli_secret() {
        let ephemeral = EphemeralDir::create("test-claude").unwrap();
        let passthrough = vec![
            "--settings".to_string(),
            r#"{"theme":"dark","env":{"CUSTOM_FLAG":"yes"}}"#.to_string(),
            "-p".to_string(),
            "hello".to_string(),
        ];
        let ctx = LaunchContext {
            gateway_url: "https://gate.example.com/v1/",
            api_key: "cg_secret_token_999",
            requested_model: Some("gpt-5.4"),
            bootstrap: None,
            passthrough_args: &passthrough,
            ephemeral: &ephemeral,
            no_ws: false,
            no_telemetry: true,
            dry_run: true,
        };
        let plan = ClaudeAdapter.prepare(&ctx).unwrap();

        // API key must NEVER appear in command-line argv.
        assert!(!plan.args.iter().any(|a| a.contains("cg_secret_token_999")));
        assert!(plan.args.contains(&"--settings".to_string()));
        assert!(plan.args.contains(&"-p".to_string()));

        let parsed: Value = serde_json::from_str(&plan.generated_files[0].content).unwrap();
        assert_eq!(parsed["theme"], "dark");
        assert_eq!(parsed["env"]["CUSTOM_FLAG"], "yes");
        assert_eq!(
            parsed["env"]["ANTHROPIC_BASE_URL"],
            "https://gate.example.com"
        );
        assert_eq!(parsed["env"]["ANTHROPIC_AUTH_TOKEN"], "cg_secret_token_999");
        assert_eq!(parsed["env"]["ANTHROPIC_API_KEY"], "");
        assert_eq!(parsed["env"]["ENABLE_TOOL_SEARCH"], "false");
        assert_eq!(
            parsed["env"]["CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"],
            "1"
        );
    }
}
