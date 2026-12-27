use std::process::Command;

use crate::adapters::all_adapters;
use crate::client::FaroClient;
use crate::config::{mask_secret, resolve_auth};
use crate::error::CliResult;
use crate::runner::find_executable_optional;

pub fn run_models(
    profile: Option<&str>,
    gateway: Option<&str>,
    protocol_filter: Option<&str>,
    json_out: bool,
) -> CliResult<()> {
    let auth = resolve_auth(profile, gateway)?;
    let client = FaroClient::new(15);
    let (info, _) = client.fetch_bootstrap(&auth.gateway_url, &auth.api_key)?;

    let filter = protocol_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let models: Vec<_> = info
        .models
        .into_iter()
        .filter(|model| match &filter {
            Some(proto) => model
                .protocols
                .iter()
                .any(|p| p.eq_ignore_ascii_case(proto)),
            None => true,
        })
        .collect();

    if json_out {
        println!("{}", serde_json::to_string_pretty(&models)?);
        return Ok(());
    }

    if models.is_empty() {
        println!("No authorized models found on {}.", auth.gateway_url);
        return Ok(());
    }

    println!("{:<36}  {:<36}  TYPE", "MODEL", "PROTOCOLS");
    for model in models {
        let protos = model.protocols.join(", ");
        let kind = if model.is_route_rule {
            "rule"
        } else {
            "upstream"
        };
        println!("{:<36}  {:<36}  {}", model.id, protos, kind);
    }
    Ok(())
}

pub fn run_doctor(profile: Option<&str>, gateway: Option<&str>) -> CliResult<()> {
    println!("Faro CLI v{}", env!("CARGO_PKG_VERSION"));
    println!();

    println!("== Gateway & Credentials ==");
    match resolve_auth(profile, gateway) {
        Ok(auth) => {
            println!("  Profile:   {}", auth.profile_name);
            println!("  Gateway:   {}", auth.gateway_url);
            println!("  API Key:   {}", mask_secret(&auth.api_key));
            let client = FaroClient::new(10);
            match client.health_check(&auth.gateway_url) {
                Ok(ms) => println!("  Healthz:   ok ({ms}ms)"),
                Err(err) => println!("  Healthz:   FAILED ({})", err.message),
            }
            match client.fetch_bootstrap(&auth.gateway_url, &auth.api_key) {
                Ok((info, ms)) => {
                    println!(
                        "  Bootstrap: ok ({ms}ms, server {}, key '{}', {} models)",
                        info.server_version,
                        info.key.name,
                        info.models.len()
                    );
                }
                Err(err) => println!("  Bootstrap: FAILED ({})", err.message),
            }
        }
        Err(err) => {
            println!("  Not signed in: {}", err.message);
        }
    }

    println!();
    println!("== Installed Coding Agents ==");
    for adapter in all_adapters() {
        let found = find_executable_optional(adapter.executables());
        match found {
            Some(path) => {
                let version = probe_version(&path).unwrap_or_else(|| "installed".to_string());
                println!(
                    "  {:<12}  [ok]   {} ({})",
                    adapter.id(),
                    path.display(),
                    version
                );
            }
            None => {
                println!(
                    "  {:<12}  [miss] not on PATH ({})",
                    adapter.id(),
                    adapter.executables().join(" / ")
                );
            }
        }
    }

    println!();
    println!("== Shell Environment Check ==");
    const CONFLICT_VARS: &[(&str, &str)] = &[
        (
            "ANTHROPIC_API_KEY",
            "cleared automatically by `faro claude` to avoid auth header conflicts",
        ),
        (
            "CLAUDE_CODE_USE_BEDROCK",
            "cleared automatically by `faro claude`",
        ),
        (
            "CLAUDE_CODE_USE_VERTEX",
            "cleared automatically by `faro claude`",
        ),
        (
            "CLAUDE_CODE_USE_FOUNDRY",
            "cleared automatically by `faro claude`",
        ),
        ("AGY_ADC_AUTH", "cleared automatically by `faro agy`"),
        ("OPENAI_BASE_URL", "cleared automatically by `faro codex`"),
    ];
    let mut found_any = false;
    for (var, note) in CONFLICT_VARS {
        if let Ok(val) = std::env::var(var)
            && !val.trim().is_empty()
        {
            found_any = true;
            println!("  [warn] {var} is set in shell ({note})");
        }
    }
    if !found_any {
        println!("  [ok]   no conflicting provider environment variables detected");
    }

    Ok(())
}

pub fn probe_version(program: &std::path::Path) -> Option<String> {
    let output = Command::new(program).arg("--version").output().ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let line = stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    Some(line.chars().take(64).collect())
}
