use std::{
    env,
    os::unix::process::CommandExt,
    process::{Command, ExitCode},
};

use anyhow::{Context, Result, bail};
use clap::{CommandFactory, Parser, Subcommand};
use clap_complete::Shell;

use crate::{flags::Flags, workspace::Workspace};

mod agent_config;
mod client;
mod config;
mod daybreak;
mod flags;
mod process;
mod project_config;
mod prompt;
mod sandbox;
mod session;
mod signals;
mod socket;
mod supervisor;
mod volumes;
mod workspace;

#[derive(Subcommand, Debug)]
enum Action {
    /// Log in on the host using Pi's credential store (no sandbox required)
    Login {
        #[arg(value_parser = ["anthropic-console"], default_value = "anthropic-console")]
        provider: String,
    },
}

/// rai sandbox wrapper
#[derive(Parser, Debug)]
#[command(version, about, long_about = None, disable_help_subcommand = true)]
pub struct Args {
    #[command(subcommand)]
    action: Option<Action>,

    /// Generate shell completions for the given shell
    #[arg(long, value_name = "SHELL")]
    completions: Option<Shell>,

    /// Share CWD, starting in the read-write sandbox
    #[arg(short, long, conflicts_with = "ro_cwd")]
    cwd: bool,

    /// Share CWD, starting in the read-only sandbox
    #[arg(short, long)]
    ro_cwd: bool,

    /// Share CWD, starting in the read-write sandbox with a writable .git
    #[arg(short, long, conflicts_with = "ro_cwd")]
    git: bool,

    /// Search mode - a separate workspace that only provides web search
    #[arg(short, long, conflicts_with_all = ["cwd", "ro_cwd", "git", "bare"])]
    search: bool,

    /// Bare mode - a separate workspace that provides no tools
    #[arg(short, long, conflicts_with_all = ["cwd", "ro_cwd", "git"])]
    bare: bool,

    /// Start with this model, as <provider>/<id>
    #[arg(short, long)]
    model: Option<project_config::ModelKey>,

    /// Model for subagents, as <provider>/<id>, or "inherit" to use the main model
    #[arg(long, value_name = "MODEL", conflicts_with_all = ["search", "bare"])]
    subagent_model: Option<project_config::SubagentModel>,

    /// Start with Daybreak on for OpenAI models (blue unless --daybreak=red)
    #[arg(
        long,
        value_enum,
        value_name = "PROGRAM",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "blue"
    )]
    daybreak: Option<daybreak::Daybreak>,
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode> {
    match env::args().nth(1).as_deref() {
        Some(supervisor::SUBCOMMAND) => return supervisor::run().map(|()| ExitCode::SUCCESS),
        Some(session::SUBCOMMAND) => return session::run().map(|()| ExitCode::SUCCESS),
        _ => {}
    }

    let args = Args::parse();

    if let Some(shell) = args.completions {
        let mut cmd = Args::command();
        let name = cmd.get_name().to_string();
        clap_complete::generate(shell, &mut cmd, name, &mut std::io::stdout());
        return Ok(ExitCode::SUCCESS);
    }

    if let Some(Action::Login { provider }) = &args.action {
        let bridge = env::var_os("SPRRW_RAI_PI_BRIDGE").context("SPRRW_RAI_PI_BRIDGE is not set")?;
        let error = Command::new(bridge).args(["login", provider]).exec();
        bail!("Failed to start provider login: {error}");
    }

    let flags = Flags::from_args(&args)?;
    let workspace = Workspace::resolve(&flags)?;
    client::launch(&workspace, &flags)
}

pub fn env_var(name: &str) -> Result<String> {
    env::var(name).with_context(|| format!("{name} is not set"))
}
