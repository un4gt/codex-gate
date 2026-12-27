mod adapters;
mod alias;
mod auth;
mod client;
mod codex_catalog;
mod config;
mod doctor;
mod error;
mod runner;
mod setup;

use clap::{Args, Parser, Subcommand};

use crate::adapters::{LaunchContext, find_adapter};
use crate::client::FaroClient;
use crate::config::{DEFAULT_PROFILE, resolve_auth};
use crate::error::{CliError, CliResult};
use crate::runner::EphemeralDir;

#[derive(Parser, Debug)]
#[command(
    name = "faro",
    version,
    about = "Zero-config coding agent launcher for Faro AI Gateway"
)]
struct Cli {
    /// Credential profile name (defaults to active profile)
    #[arg(long, global = true, env = "FARO_PROFILE")]
    profile: Option<String>,

    /// Override Faro gateway URL for this invocation
    #[arg(long, global = true, env = "FARO_GATEWAY_URL")]
    gateway: Option<String>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Sign in to a Faro gateway via browser PKCE approval or an existing API key
    Login {
        /// Faro gateway URL (e.g. http://127.0.0.1:8080)
        gateway_url: Option<String>,
        /// Device label shown in the Faro console when approving
        #[arg(long)]
        name: Option<String>,
        /// Print authorization URL instead of starting a local callback server (for SSH/headless)
        #[arg(long)]
        no_browser: bool,
        /// Sign in using an existing client API key instead of browser approval
        #[arg(long)]
        with_key: bool,
        /// Provide client API key directly (implies --with-key; prefer FARO_API_KEY env var)
        #[arg(long)]
        api_key: Option<String>,
    },

    /// Remove stored credentials for a profile
    Logout,

    /// Inspect or switch stored Faro credentials
    Auth {
        #[command(subcommand)]
        action: AuthCommand,
    },

    /// List models authorized for the active Faro API key
    Models {
        #[command(subcommand)]
        picker: Option<Picker>,
        /// Filter models by protocol (chat_completions, responses, messages, gemini)
        #[arg(long)]
        protocol: Option<String>,
        /// Emit machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Check gateway connectivity, local coding agents, and conflicting shell env vars
    Doctor,

    /// Persist reversible Faro configuration with byte-for-byte backup (codex, claude, pi, droid, dsh, or list)
    Setup {
        /// Target agent config to write (`codex`, `claude`, `pi`, `droid`, `dsh`, or `list`)
        target: String,
        /// Skip fetching gateway model catalog when generating persistent config
        #[arg(long)]
        offline: bool,
    },

    /// Restore original configuration byte-for-byte from a Faro setup receipt
    Reset {
        /// Target agent config to restore (`codex`, `claude`, `pi`, `droid`, `dsh`)
        target: String,
    },

    /// Install, list, or remove transparent PATH alias shims (so typing `claude` runs `faro claude`)
    Alias {
        #[command(subcommand)]
        action: AliasCommand,
    },

    /// Launch Claude Code routed through Faro without modifying ~/.claude/settings.json
    Claude(AgentLaunchArgs),

    /// Launch OpenAI Codex CLI routed through Faro without modifying ~/.codex/config.toml
    Codex(CodexLaunchArgs),

    /// Launch Antigravity CLI (agy) routed through Faro without modifying settings.json
    Agy(AgentLaunchArgs),

    /// Launch OpenCode routed through Faro without modifying opencode.json
    Opencode(AgentLaunchArgs),

    /// Launch Grok Build routed through Faro via isolated GROK_CONFIG_PATH
    Grok(AgentLaunchArgs),

    /// Launch Hermes Agent routed through Faro via `--provider custom`
    Hermes(AgentLaunchArgs),

    /// Launch Pi coding agent routed through Faro via isolated `--agent-dir`
    Pi(AgentLaunchArgs),

    /// Launch Prime Agent routed through Faro via isolated config & daemon socket
    #[command(name = "prime-agent", alias = "prime")]
    PrimeAgent(AgentLaunchArgs),

    /// Launch Cline CLI routed through Faro via isolated CLINE_DIR
    Cline(AgentLaunchArgs),

    /// Launch Kilo Code routed through Faro via isolated KILO_CONFIG
    Kilo(AgentLaunchArgs),

    /// Launch Oh My Pi (omp) routed through Faro with OMP_SKIP_SETUP=1
    Omp(AgentLaunchArgs),

    /// Launch ZCode routed through Faro via paired isolated provider config files
    Zcode(AgentLaunchArgs),

    /// Launch Unreal Agent routed through Faro via pure env vars (Responses/Messages)
    Unreal(AgentLaunchArgs),

    /// Launch Crush routed through Faro via isolated crushrc and data directory
    Crush(AgentLaunchArgs),

    /// Launch Factory Droid routed through Faro via merged ephemeral `--settings`
    Droid(AgentLaunchArgs),

    /// Launch DeepSeek Harness routed through Faro via ephemeral `--patch` YAML (use `faro setup dsh` for persistent web/desktop)
    Dsh(AgentLaunchArgs),

    /// Run any arbitrary command with Faro OpenAI/Anthropic/Gemini env vars injected
    Run {
        /// Print the launch plan (with redacted secrets) instead of running
        #[arg(long)]
        dry_run: bool,
        /// Command and arguments to execute (pass after `--`)
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
}

#[derive(Subcommand, Debug)]
enum Picker {
    /// Show or set the local Codex picker order. This never changes gateway permissions.
    Codex(PickerArgs),
    /// Show or set the local Claude Code picker order.
    Claude(PickerArgs),
}

#[derive(Args, Debug)]
struct PickerArgs {
    /// Model IDs in display order (space or comma separated)
    #[arg(value_delimiter = ',')]
    models: Vec<String>,
    /// Use all visible models authorized by the gateway
    #[arg(long, conflicts_with = "models")]
    reset: bool,
}

#[derive(Subcommand, Debug)]
enum AuthCommand {
    /// Check active profile, gateway reachability, and authorized model count
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Print the raw API key to stdout (for credential helpers such as apiKeyHelper)
    Token,
    /// Switch the active credential profile
    Use {
        /// Profile name to activate
        profile: String,
    },
}

#[derive(Subcommand, Debug)]
enum AliasCommand {
    /// Install PATH wrapper shims that delegate directly to `faro <agent>`
    Install {
        /// Install shims for all supported agents
        #[arg(long)]
        all: bool,
        /// Overwrite existing non-Faro files in the shim directory
        #[arg(long)]
        force: bool,
        /// Agent names to shim (e.g. claude codex agy)
        agents: Vec<String>,
    },
    /// Remove previously installed Faro PATH wrapper shims
    Remove {
        /// Remove all Faro-managed shims in the shim directory
        #[arg(long)]
        all: bool,
        /// Agent names to unshim
        agents: Vec<String>,
    },
    /// List installed Faro alias shims and the shim directory
    List,
}

#[derive(Args, Debug)]
struct AgentLaunchArgs {
    /// Model ID or Faro route alias (e.g. gpt-main, claude-sonnet-4-5)
    #[arg(short = 'm', long)]
    model: Option<String>,

    /// Disable non-essential client telemetry where supported
    #[arg(long)]
    no_telemetry: bool,

    /// Print the zero-config launch plan (with redacted secrets) instead of launching
    #[arg(long)]
    dry_run: bool,

    /// Skip pre-launch gateway bootstrap check
    #[arg(long)]
    offline: bool,

    /// Additional arguments forwarded directly to the underlying agent CLI
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    args: Vec<String>,
}

#[derive(Args, Debug)]
struct CodexLaunchArgs {
    /// Model ID or Faro route alias (e.g. gpt-main)
    #[arg(short = 'm', long)]
    model: Option<String>,

    /// Disable Responses WebSocket transport (use HTTP SSE only)
    #[arg(long)]
    no_ws: bool,

    /// Disable non-essential client telemetry / startup update checks
    #[arg(long)]
    no_telemetry: bool,

    /// Print the zero-config launch plan (with redacted secrets) instead of launching
    #[arg(long)]
    dry_run: bool,

    /// Skip pre-launch gateway bootstrap check
    #[arg(long)]
    offline: bool,

    /// Additional arguments forwarded directly to codex
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    args: Vec<String>,
}

struct LaunchRequest<'a> {
    adapter_id: &'a str,
    profile: Option<&'a str>,
    gateway: Option<&'a str>,
    model: Option<&'a str>,
    no_ws: bool,
    no_telemetry: bool,
    dry_run: bool,
    offline: bool,
    passthrough: &'a [String],
}

fn launch_standard(
    adapter_id: &str,
    profile: Option<&str>,
    gateway: Option<&str>,
    args: &AgentLaunchArgs,
) -> CliResult<i32> {
    launch_agent(LaunchRequest {
        adapter_id,
        profile,
        gateway,
        model: args.model.as_deref(),
        no_ws: false,
        no_telemetry: args.no_telemetry,
        dry_run: args.dry_run,
        offline: args.offline,
        passthrough: &args.args,
    })
}

fn launch_agent(req: LaunchRequest<'_>) -> CliResult<i32> {
    let auth = resolve_auth(req.profile, req.gateway)?;
    let adapter = find_adapter(req.adapter_id)
        .ok_or_else(|| CliError::new(format!("unknown agent adapter '{}'", req.adapter_id)))?;

    let bootstrap = if req.offline {
        None
    } else {
        let client = FaroClient::new(4);
        match client.fetch_bootstrap(&auth.gateway_url, &auth.api_key) {
            Ok((info, _)) => {
                if let Some(requested) = req.model
                    && !info.models.is_empty()
                    && !info.models.iter().any(|m| m.id == requested)
                {
                    let sample: Vec<&str> =
                        info.models.iter().take(5).map(|m| m.id.as_str()).collect();
                    eprintln!(
                        "Warning: model '{requested}' was not listed in authorized models (e.g. {}). Continuing anyway (wildcard rules may still match).",
                        sample.join(", ")
                    );
                }
                Some(info)
            }
            Err(err) if err.message.contains("HTTP 401") || err.message.contains("HTTP 403") => {
                return Err(err);
            }
            Err(err) => {
                eprintln!(
                    "Warning: could not fetch gateway catalog ({}); proceeding with direct launch.",
                    err.message
                );
                None
            }
        }
    };

    let ephemeral = EphemeralDir::create(adapter.id())?;
    let ctx = LaunchContext {
        gateway_url: &auth.gateway_url,
        api_key: &auth.api_key,
        requested_model: req.model,
        bootstrap: bootstrap.as_ref(),
        passthrough_args: req.passthrough,
        ephemeral: &ephemeral,
        no_ws: req.no_ws,
        no_telemetry: req.no_telemetry,
        dry_run: req.dry_run,
    };

    let plan = adapter.prepare(&ctx)?;
    if req.dry_run {
        plan.print_dry_run(&auth.api_key);
        return Ok(0);
    }

    plan.execute()
}

fn run() -> CliResult<i32> {
    let cli = Cli::parse();
    let profile = cli.profile.as_deref();
    let gateway = cli.gateway.as_deref();

    match cli.command {
        Commands::Login {
            gateway_url,
            name,
            no_browser,
            with_key,
            api_key,
        } => {
            auth::run_login(auth::LoginOptions {
                gateway_url: gateway_url.or_else(|| cli.gateway.clone()),
                profile: cli.profile.unwrap_or_else(|| DEFAULT_PROFILE.to_string()),
                device_name: name,
                no_browser,
                with_key,
                api_key,
            })?;
            Ok(0)
        }
        Commands::Logout => {
            auth::run_logout(profile)?;
            Ok(0)
        }
        Commands::Auth { action } => {
            match action {
                AuthCommand::Status { json } => auth::run_auth_status(profile, gateway, json)?,
                AuthCommand::Token => auth::run_auth_token(profile, gateway)?,
                AuthCommand::Use { profile: target } => auth::run_auth_use(&target)?,
            }
            Ok(0)
        }
        Commands::Models {
            protocol,
            json,
            picker,
        } => {
            match picker {
                Some(Picker::Codex(args)) => config::preferences("codex", args.models, args.reset)?,
                Some(Picker::Claude(args)) => {
                    config::preferences("claude", args.models, args.reset)?
                }
                None => doctor::run_models(profile, gateway, protocol.as_deref(), json)?,
            }
            Ok(0)
        }
        Commands::Doctor => {
            doctor::run_doctor(profile, gateway)?;
            Ok(0)
        }
        Commands::Setup { target, offline } => {
            setup::run_setup(&target, profile, gateway, offline)?;
            Ok(0)
        }
        Commands::Reset { target } => {
            setup::run_reset(&target)?;
            Ok(0)
        }
        Commands::Alias { action } => {
            match action {
                AliasCommand::Install { all, force, agents } => {
                    alias::run_alias_install(&agents, all, force)?
                }
                AliasCommand::Remove { all, agents } => alias::run_alias_remove(&agents, all)?,
                AliasCommand::List => alias::run_alias_list()?,
            }
            Ok(0)
        }
        Commands::Claude(args) => launch_standard("claude", profile, gateway, &args),
        Commands::Codex(args) => launch_agent(LaunchRequest {
            adapter_id: "codex",
            profile,
            gateway,
            model: args.model.as_deref(),
            no_ws: args.no_ws,
            no_telemetry: args.no_telemetry,
            dry_run: args.dry_run,
            offline: args.offline,
            passthrough: &args.args,
        }),
        Commands::Agy(args) => launch_standard("agy", profile, gateway, &args),
        Commands::Opencode(args) => launch_standard("opencode", profile, gateway, &args),
        Commands::Grok(args) => launch_standard("grok", profile, gateway, &args),
        Commands::Hermes(args) => launch_standard("hermes", profile, gateway, &args),
        Commands::Pi(args) => launch_standard("pi", profile, gateway, &args),
        Commands::PrimeAgent(args) => launch_standard("prime-agent", profile, gateway, &args),
        Commands::Cline(args) => launch_standard("cline", profile, gateway, &args),
        Commands::Kilo(args) => launch_standard("kilo", profile, gateway, &args),
        Commands::Omp(args) => launch_standard("omp", profile, gateway, &args),
        Commands::Zcode(args) => launch_standard("zcode", profile, gateway, &args),
        Commands::Unreal(args) => launch_standard("unreal", profile, gateway, &args),
        Commands::Crush(args) => launch_standard("crush", profile, gateway, &args),
        Commands::Droid(args) => launch_standard("droid", profile, gateway, &args),
        Commands::Dsh(args) => launch_standard("dsh", profile, gateway, &args),
        Commands::Run { dry_run, command } => {
            let auth = resolve_auth(profile, gateway)?;
            let plan = adapters::generic::prepare_generic_run(
                &auth.gateway_url,
                &auth.api_key,
                &command,
                dry_run,
            )?;
            if dry_run {
                plan.print_dry_run(&auth.api_key);
                return Ok(0);
            }
            plan.execute()
        }
    }
}

fn main() {
    match run() {
        Ok(code) => {
            if code != 0 {
                std::process::exit(code);
            }
        }
        Err(err) => {
            eprintln!("error: {}", err.message);
            std::process::exit(err.exit_code);
        }
    }
}
