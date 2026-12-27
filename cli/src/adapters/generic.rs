use crate::error::{CliError, CliResult};
use crate::runner::{LaunchPlan, find_executable};

pub fn prepare_generic_run(
    gateway_url: &str,
    api_key: &str,
    command: &[String],
    dry_run: bool,
) -> CliResult<LaunchPlan> {
    let Some((first, rest)) = command.split_first() else {
        return Err(CliError::new(
            "missing command to execute. Usage: `faro run -- <command> [args...]`",
        ));
    };

    let program = match find_executable(&[first.as_str()], first) {
        Ok(path) => path,
        Err(_) if dry_run => std::path::PathBuf::from(first),
        Err(err) => return Err(err),
    };

    let origin = gateway_url.trim().trim_end_matches('/');
    let openai_v1 = if origin.ends_with("/v1") {
        origin.to_string()
    } else {
        format!("{origin}/v1")
    };
    let root_origin = origin
        .strip_suffix("/v1")
        .unwrap_or(origin)
        .trim_end_matches('/')
        .to_string();

    Ok(LaunchPlan {
        program,
        args: rest.to_vec(),
        env_set: vec![
            ("FARO_GATEWAY_URL".to_string(), root_origin.clone()),
            ("FARO_API_KEY".to_string(), api_key.to_string()),
            ("OPENAI_BASE_URL".to_string(), openai_v1),
            ("OPENAI_API_KEY".to_string(), api_key.to_string()),
            ("ANTHROPIC_BASE_URL".to_string(), root_origin.clone()),
            ("ANTHROPIC_AUTH_TOKEN".to_string(), api_key.to_string()),
            ("ANTHROPIC_API_KEY".to_string(), String::new()),
            ("GOOGLE_GEMINI_BASE_URL".to_string(), root_origin),
            ("GEMINI_API_KEY".to_string(), api_key.to_string()),
        ],
        env_remove: vec![
            "AGY_ADC_AUTH".to_string(),
            "CLAUDE_CODE_USE_BEDROCK".to_string(),
            "CLAUDE_CODE_USE_VERTEX".to_string(),
            "CLAUDE_CODE_USE_FOUNDRY".to_string(),
        ],
        generated_files: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_run_injects_all_protocol_base_urls_and_keys() {
        let plan = prepare_generic_run(
            "https://faro.example.com/",
            "cg_run_secret",
            &["python3".to_string(), "script.py".to_string()],
            true,
        )
        .unwrap();
        let env_map: std::collections::HashMap<_, _> = plan.env_set.into_iter().collect();
        assert_eq!(env_map["OPENAI_BASE_URL"], "https://faro.example.com/v1");
        assert_eq!(env_map["ANTHROPIC_BASE_URL"], "https://faro.example.com");
        assert_eq!(env_map["ANTHROPIC_AUTH_TOKEN"], "cg_run_secret");
        assert_eq!(env_map["ANTHROPIC_API_KEY"], "");
        assert_eq!(
            env_map["GOOGLE_GEMINI_BASE_URL"],
            "https://faro.example.com"
        );
        assert_eq!(env_map["GEMINI_API_KEY"], "cg_run_secret");
    }
}
