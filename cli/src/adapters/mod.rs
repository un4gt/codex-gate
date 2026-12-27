pub mod agy;
pub mod claude;
pub mod cline;
pub mod codex;
pub mod crush;
pub mod droid;
pub mod dsh;
pub mod generic;
pub mod grok;
pub mod hermes;
pub mod kilo;
pub mod opencode;
pub mod pi_family;
pub mod unreal;
pub mod zcode;

use std::fs;
use std::path::PathBuf;

use serde_json::Value;

use crate::client::BootstrapInfo;
use crate::error::{CliError, CliResult};
use crate::runner::{EphemeralDir, LaunchPlan, find_executable};

pub struct LaunchContext<'a> {
    pub gateway_url: &'a str,
    pub api_key: &'a str,
    pub requested_model: Option<&'a str>,
    pub bootstrap: Option<&'a BootstrapInfo>,
    pub passthrough_args: &'a [String],
    pub ephemeral: &'a EphemeralDir,
    pub no_ws: bool,
    pub no_telemetry: bool,
    pub dry_run: bool,
}

#[derive(Clone, Copy)]
pub struct ModelRoute<'a> {
    pub id: &'a str,
    pub protocol: &'static str,
}

/// Pick one supported wire protocol per model, in the adapter's preference order.
/// A missing ID can be a wildcard alias. A listed ID has authoritative protocols.
pub fn model_routes<'a>(
    bootstrap: Option<&'a BootstrapInfo>,
    requested: Option<&'a str>,
    protocols: &[&'static str],
    offline_default: &'static str,
) -> CliResult<Vec<ModelRoute<'a>>> {
    let Some(&default_protocol) = protocols.first() else {
        return Err(CliError::new("agent must support at least one protocol"));
    };
    let mut routes = Vec::new();
    if let Some(info) = bootstrap {
        for model in &info.models {
            let protocol = protocols
                .iter()
                .copied()
                .find(|protocol| model.protocols.iter().any(|p| p == protocol));
            if let Some(protocol) = protocol {
                routes.push(ModelRoute {
                    id: &model.id,
                    protocol,
                });
            } else if requested == Some(&model.id) && info.has_protocol_metadata() {
                return Err(CliError::new(format!(
                    "model '{}' supports {}, but this agent needs {}. Check `faro models` for a compatible model.",
                    model.id,
                    model.protocols.join(", "),
                    protocols.join(" or ")
                )));
            }
        }
    }
    if let Some(id) = requested {
        if let Some(index) = routes.iter().position(|m| m.id == id) {
            routes[..=index].rotate_right(1);
        } else {
            let protocol =
                if id.to_ascii_lowercase().contains("claude") && protocols.contains(&"messages") {
                    "messages"
                } else {
                    default_protocol
                };
            routes.insert(0, ModelRoute { id, protocol });
        }
    }
    if routes.is_empty() {
        // Legacy /v1/models returns IDs without per-model protocol metadata.
        if bootstrap.is_some_and(BootstrapInfo::has_protocol_metadata) {
            return Err(CliError::new(format!(
                "no authorized model supports {}. Check `faro models` or specify a wildcard route with --model.",
                protocols.join(" or ")
            )));
        }
        routes.push(ModelRoute {
            id: offline_default,
            protocol: default_protocol,
        });
    }
    Ok(routes)
}

/// Merge an explicit settings object without silently dropping invalid files or
/// consuming prompt text that follows the agent's own option terminator.
fn extract_settings(args: &[String]) -> CliResult<(Option<Value>, Vec<String>)> {
    let mut passthrough = Vec::new();
    let mut settings = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            passthrough.push(arg.clone());
            passthrough.extend(iter.cloned());
            break;
        }
        let raw = if arg == "--settings" {
            iter.next()
                .ok_or_else(|| CliError::new("missing value for --settings"))?
                .as_str()
        } else if let Some(raw) = arg.strip_prefix("--settings=") {
            raw
        } else {
            passthrough.push(arg.clone());
            continue;
        };
        let raw = raw.trim();
        let text = if raw.starts_with('{') {
            raw.to_string()
        } else {
            fs::read_to_string(raw)
                .map_err(|e| CliError::new(format!("cannot read --settings file: {e}")))?
        };
        let parsed: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
            .map_err(|e| CliError::new(format!("invalid --settings JSON: {e}")))?;
        if !parsed.is_object() {
            return Err(CliError::new("--settings must contain a JSON object"));
        }
        settings = Some(parsed);
    }
    Ok((settings, passthrough))
}

pub trait AgentAdapter: Send + Sync {
    fn id(&self) -> &'static str;
    fn aliases(&self) -> &'static [&'static str] {
        &[]
    }
    fn display_name(&self) -> &'static str;
    fn executables(&self) -> &'static [&'static str];
    fn prepare(&self, ctx: &LaunchContext<'_>) -> CliResult<LaunchPlan>;
}

pub fn resolve_program(adapter: &dyn AgentAdapter, dry_run: bool) -> CliResult<PathBuf> {
    match find_executable(adapter.executables(), adapter.display_name()) {
        Ok(path) => Ok(path),
        Err(_) if dry_run => Ok(PathBuf::from(adapter.executables()[0])),
        Err(err) => Err(err),
    }
}

pub fn all_adapters() -> Vec<Box<dyn AgentAdapter>> {
    vec![
        Box::new(claude::ClaudeAdapter),
        Box::new(codex::CodexAdapter),
        Box::new(agy::AgyAdapter),
        Box::new(opencode::OpenCodeAdapter),
        Box::new(grok::GrokAdapter),
        Box::new(hermes::HermesAdapter),
        Box::new(pi_family::PiAdapter),
        Box::new(pi_family::PrimeAgentAdapter),
        Box::new(cline::ClineAdapter),
        Box::new(kilo::KiloAdapter),
        Box::new(pi_family::OmpAdapter),
        Box::new(zcode::ZCodeAdapter),
        Box::new(unreal::UnrealAdapter),
        Box::new(crush::CrushAdapter),
        Box::new(droid::DroidAdapter),
        Box::new(dsh::DshAdapter),
    ]
}

pub fn find_adapter(id: &str) -> Option<Box<dyn AgentAdapter>> {
    all_adapters().into_iter().find(|adapter| {
        adapter.id().eq_ignore_ascii_case(id)
            || adapter
                .aliases()
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(id))
    })
}
