use std::process::Command;

use comfy_table::{ColumnConstraint, ContentArrangement, Table, presets::ASCII_MARKDOWN};
use terminal_size::{Width, terminal_size_of};

use crate::adapters::all_adapters;
use crate::client::{BootstrapModel, FaroClient};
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

    let width = terminal_size_of(std::io::stdout()).map(|(Width(width), _)| width);
    println!("{}", model_table(&models, width));
    Ok(())
}

fn model_table(models: &[BootstrapModel], terminal_width: Option<u16>) -> Table {
    let mut table = Table::new();
    table
        .load_preset(ASCII_MARKDOWN)
        .set_header(["MODEL", "PROTOCOLS", "TYPE"]);

    let mut protocol_width = "PROTOCOLS".len();
    for model in models {
        let protocols = model.protocols.join(" | ");
        // Wrapping at a pipe leaves its surrounding spaces in the segments.
        for segment in protocols.split('|') {
            protocol_width = protocol_width.max(segment.len());
        }
        let kind = if model.is_route_rule {
            "rule"
        } else {
            "upstream"
        };
        table.add_row([model.id.as_str(), protocols.as_str(), kind]);
    }

    if let Some(width) = terminal_width {
        if let Some(column) = table.column_mut(1) {
            column.set_delimiter('|');
        }
        table
            .set_width(width)
            .set_content_arrangement(ContentArrangement::Dynamic);
        // Keep IDs copyable when a single protocol fits beside them.
        const PIPES_AND_PADDING: usize = 4 + 3 * 2;
        let widths = table.column_max_content_widths();
        let required =
            usize::from(widths[0]) + protocol_width + usize::from(widths[2]) + PIPES_AND_PADDING;
        if required <= usize::from(width) {
            table.set_constraints([ColumnConstraint::ContentWidth]);
        }
    }
    table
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_table_aligns_long_ids_and_wraps_protocols_first() {
        let models = [
            BootstrapModel {
                id: "codex-auto-review".into(),
                protocols: vec!["responses".into()],
                is_route_rule: false,
            },
            BootstrapModel {
                id: "deepseek-ai/DeepSeek-V4.1-Flash-1017[1m]".into(),
                protocols: vec![
                    "chat_completions".into(),
                    "responses".into(),
                    "messages".into(),
                ],
                is_route_rule: true,
            },
        ];
        let full = model_table(&models, None).to_string();
        assert!(full.contains("| chat_completions | responses | messages | rule"));
        assert_eq!(full.lines().count(), 4);

        let narrow = model_table(&models, Some(80)).to_string();
        assert!(narrow.contains(&models[1].id));
        assert!(narrow.contains("responses | messages"));
        assert!(!narrow.contains("chat_completions |"));
        assert!(narrow.lines().all(|line| line.len() <= 80));

        for output in [full, narrow] {
            let header = output.lines().next().unwrap();
            assert_eq!(header.matches('|').count(), 4);
            for (column, _) in header.match_indices('|') {
                assert!(
                    output
                        .lines()
                        .all(|line| line.as_bytes().get(column) == Some(&b'|'))
                );
            }
        }
    }
}
