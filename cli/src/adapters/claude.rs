use serde_json::{Map, Value, json};

use crate::adapters::{AgentAdapter, LaunchContext, resolve_program};
use crate::client::BootstrapInfo;
use crate::config::{gateway_root, read_preferences};
use crate::error::{CliError, CliResult};
use crate::runner::{EphemeralFilePreview, LaunchPlan};

pub struct ClaudeAdapter;

/// Claude Code's native chooser accepts ordered rows independent of model permissions.
pub fn apply_picker(
    settings: &mut Map<String, Value>,
    bootstrap: Option<&BootstrapInfo>,
    requested: Option<&str>,
) -> CliResult<Option<String>> {
    let Some(info) = bootstrap.filter(|info| info.has_protocol_metadata()) else {
        return Ok(None);
    };
    let routes = super::model_routes(Some(info), requested, &["messages"], "claude-sonnet-4-5")?;
    let preferences = read_preferences("claude")?;
    let mut listed: Vec<_> = routes
        .iter()
        .filter(|route| Some(route.id) != requested || info.models.iter().any(|m| m.id == route.id))
        .map(|route| route.id)
        .collect();
    if !preferences.is_empty() {
        listed = preferences
            .iter()
            .map(String::as_str)
            .filter(|id| listed.contains(id))
            .collect();
        if listed.is_empty() && requested.is_none() {
            return Err(CliError::new(
                "no preferred Claude model supports Messages for this credential. Run `faro models claude --reset` or choose other models.",
            ));
        }
    }
    let selected = requested.or_else(|| listed.first().copied());
    if let Some(model) = selected {
        settings.insert("model".into(), json!(model));
    }
    let options: Vec<_> = listed
        .iter()
        .map(|id| json!({ "model": id, "label": id, "description": "Faro" }))
        .collect();
    settings.insert(
        "modelPicker".into(),
        json!({
            "replaceBuiltInOptions": true,
            "options": options,
        }),
    );
    Ok(selected.map(str::to_owned))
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
        let origin = gateway_root(ctx.gateway_url).to_string();

        let (user_settings, passthrough) = super::extract_settings(ctx.passthrough_args)?;
        let mut root = match user_settings {
            Some(Value::Object(map)) => map,
            _ => Map::new(),
        };
        root.remove("apiKeyHelper");
        let selected = apply_picker(&mut root, ctx.bootstrap, ctx.requested_model)?;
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
                if selected.is_some() { "0" } else { "1" }.to_string(),
            ),
            (
                "CLAUDE_CODE_SKIP_FAST_MODE_ORG_CHECK".to_string(),
                "1".to_string(),
            ),
            ("CLAUDE_CODE_USE_BEDROCK".to_string(), String::new()),
            ("CLAUDE_CODE_USE_VERTEX".to_string(), String::new()),
            ("CLAUDE_CODE_USE_FOUNDRY".to_string(), String::new()),
        ];

        if let Some(model) = ctx.requested_model.or(selected.as_deref())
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

        env_obj.remove("CLAUDE_CODE_OAUTH_TOKEN");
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
            "CLAUDE_CODE_OAUTH_TOKEN".to_string(),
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
