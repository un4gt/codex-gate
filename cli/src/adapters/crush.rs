use std::fs;

use crate::adapters::{AgentAdapter, LaunchContext, resolve_program};
use crate::error::CliResult;
use crate::runner::{EphemeralFilePreview, LaunchPlan};

pub struct CrushAdapter;

fn rc_quote(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "\\$")
        .replace('`', "\\`");
    format!("\"{escaped}\"")
}

impl AgentAdapter for CrushAdapter {
    fn id(&self) -> &'static str {
        "crush"
    }

    fn display_name(&self) -> &'static str {
        "Crush"
    }

    fn executables(&self) -> &'static [&'static str] {
        &["crush"]
    }

    fn prepare(&self, ctx: &LaunchContext<'_>) -> CliResult<LaunchPlan> {
        let program = resolve_program(self, ctx.dry_run)?;
        let base = ctx.gateway_url.trim().trim_end_matches('/');
        let base_v1 = if base.ends_with("/v1") {
            base.to_string()
        } else {
            format!("{base}/v1")
        };

        let mut model_ids: Vec<String> = Vec::new();
        if let Some(requested) = ctx.requested_model {
            model_ids.push(requested.to_string());
        }
        if let Some(info) = ctx.bootstrap {
            for m in &info.models {
                if m.protocols
                    .iter()
                    .any(|p| p == "chat_completions" || p == "responses")
                    && !model_ids.iter().any(|existing| existing == &m.id)
                {
                    model_ids.push(m.id.clone());
                }
            }
        }
        if model_ids.is_empty() {
            model_ids.push("gpt-5.4".to_string());
        }
        let primary_model = model_ids[0].clone();

        // Crush executes `crushrc` inside its built-in pure-Go Bash interpreter on all OSes.
        // We isolate BOTH CRUSH_GLOBAL_CONFIG and CRUSH_GLOBAL_DATA so existing user
        // `~/.local/share/crush/crush.json` state cannot override our selected model.
        let mut rc = String::new();
        rc.push_str("# Ephemeral Faro crushrc (cleaned up automatically on exit)\n");
        rc.push_str(&format!(
            "provider add faro --type completions --base-url {} --api-key \"$FARO_API_KEY\" --discover-models true\n",
            rc_quote(&base_v1)
        ));
        for model in &model_ids {
            rc.push_str(&format!(
                "model add {}\n",
                rc_quote(&format!("faro/{model}"))
            ));
        }
        rc.push_str(&format!(
            "model large {}\n",
            rc_quote(&format!("faro/{primary_model}"))
        ));
        rc.push_str(&format!(
            "model small {}\n",
            rc_quote(&format!("faro/{primary_model}"))
        ));

        let cfg_dir = ctx.ephemeral.path().join("config");
        let data_dir = ctx.ephemeral.path().join("data");
        fs::create_dir_all(&data_dir)?;
        let rc_path = ctx
            .ephemeral
            .write_secret_file("config/crushrc", rc.as_bytes())?;

        Ok(LaunchPlan {
            program,
            args: ctx.passthrough_args.to_vec(),
            env_set: vec![
                ("FARO_API_KEY".to_string(), ctx.api_key.to_string()),
                (
                    "CRUSH_GLOBAL_CONFIG".to_string(),
                    cfg_dir.to_string_lossy().into_owned(),
                ),
                (
                    "CRUSH_GLOBAL_DATA".to_string(),
                    data_dir.to_string_lossy().into_owned(),
                ),
                (
                    "CRUSH_DISABLE_PROVIDER_AUTO_UPDATE".to_string(),
                    "1".to_string(),
                ),
            ],
            env_remove: Vec::new(),
            generated_files: vec![EphemeralFilePreview {
                path: rc_path,
                content: rc,
            }],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::EphemeralDir;

    #[test]
    fn crush_adapter_isolates_config_and_data_dirs_and_generates_crushrc() {
        let ephemeral = EphemeralDir::create("test-crush").unwrap();
        let ctx = LaunchContext {
            gateway_url: "http://127.0.0.1:8080",
            api_key: "cg_crush_secret",
            requested_model: Some("gpt-5.4"),
            bootstrap: None,
            passthrough_args: &[],
            ephemeral: &ephemeral,
            no_ws: false,
            no_telemetry: false,
            dry_run: true,
        };
        let plan = CrushAdapter.prepare(&ctx).unwrap();
        assert!(plan.env_set.iter().any(|(k, _)| k == "CRUSH_GLOBAL_CONFIG"));
        assert!(plan.env_set.iter().any(|(k, _)| k == "CRUSH_GLOBAL_DATA"));
        let rc = &plan.generated_files[0].content;
        assert!(!rc.contains("cg_crush_secret"));
        assert!(rc.contains("\"$FARO_API_KEY\""));
        assert!(rc.contains("model large \"faro/gpt-5.4\""));
    }
}
