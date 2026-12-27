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

use std::path::PathBuf;

use crate::client::BootstrapInfo;
use crate::error::CliResult;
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
