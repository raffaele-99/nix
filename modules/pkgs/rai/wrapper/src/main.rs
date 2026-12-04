use clap::{CommandFactory, Parser};
use clap_complete::Shell;

use crate::{flags::Flags, workspace::Workspace};

mod client;
mod config;
mod daybreak;
mod flags;
mod lock;
mod project_config;
mod prompt;
mod sandbox;
mod session;
mod signals;
mod supervisor;
mod volumes;
mod workspace;

/// rai sandbox wrapper
#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
pub struct Args {
    /// Generate shell completions for the given shell
    #[arg(long, value_name = "SHELL")]
    completions: Option<Shell>,

    /// Share CWD, starting in the read-write sandbox
    #[arg(short, long, conflicts_with = "ro_cwd")]
    cwd: bool,

    /// Share CWD, starting in the read-only sandbox
    #[arg(long)]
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
    model: Option<String>,

    /// Model for subagents, as <provider>/<id>, or "inherit" to use the main model
    #[arg(long, value_name = "MODEL", conflicts_with_all = ["search", "bare"])]
    subagent_model: Option<String>,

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

fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    match std::env::args().nth(1).as_deref() {
        Some(supervisor::SUBCOMMAND) => return supervisor::run(),
        Some(session::SUBCOMMAND) => return session::run(),
        _ => {}
    }

    let args = Args::parse();

    if let Some(shell) = args.completions {
        let mut cmd = Args::command();
        let name = cmd.get_name().to_string();
        clap_complete::generate(shell, &mut cmd, name, &mut std::io::stdout());
        return Ok(());
    }

    let flags = Flags::from_args(&args)?;
    let workspace = Workspace::resolve(flags.share_cwd(), flags.profile)?;
    client::launch(&workspace, &flags)
}
