use std::{
    fs::TryLockError,
    net::Shutdown,
    os::unix::net::UnixStream,
    process::{Command, ExitCode},
};

use anyhow::{Context, Result, bail};

use crate::{
    agent_config::AgentConfig,
    env_var,
    flags::{Flags, Mode},
    project_config::{self, Project},
    session::Session,
    socket::{drain, hold_connection},
    supervisor,
    workspace::Workspace,
};

const START_ATTEMPTS: usize = 3;

pub fn launch(workspace: &Workspace, flags: &Flags) -> Result<ExitCode> {
    let mut session = match flags.mode {
        Mode::Session => Some(Session::start(workspace, &flags.sandbox)?),
        _ => None,
    };

    let launch_lock = workspace.launch_lock()?;
    launch_lock
        .lock()
        .context("Failed to take the launch lock")?;
    let hold = connect_or_start(workspace, flags)?;
    drop(launch_lock);

    if let Some(session) = &mut session {
        session.wait_ready(workspace)?;
    }

    let result = run_client(workspace, flags, session.as_ref().map(|s| s.id.as_str()));
    let _ = hold.shutdown(Shutdown::Both);
    result
}

fn connect_or_start(workspace: &Workspace, flags: &Flags) -> Result<UnixStream> {
    for _ in 0..START_ATTEMPTS {
        let server_lock = workspace.server_lock()?;

        match server_lock.try_lock() {
            Ok(()) => {
                drop(server_lock);
                return supervisor::spawn(workspace, &flags.project, &flags.sandbox).map(drain);
            }
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => return Err(e).context("Failed to take the server lock"),
        }

        if let Some(hold) = hold_connection(&workspace.socket()) {
            check_snapshot(workspace, &flags.project)?;
            return Ok(drain(hold));
        }

        server_lock
            .lock()
            .context("Failed to take the server lock")?;
    }

    bail!(
        "Failed to start the rai server for workspace '{}'",
        workspace.name
    )
}

fn check_snapshot(workspace: &Workspace, project: &Project) -> Result<()> {
    if project_config::load_snapshot(&workspace.project_config_snapshot())? != *project {
        bail!(
            "Sandbox settings, {} or {} changed; exit all rai clients for this workspace to apply it",
            project_config::CONFIG_FILE,
            project_config::AGENTS_FILE
        );
    }
    Ok(())
}

fn run_client(workspace: &Workspace, flags: &Flags, session: Option<&str>) -> Result<ExitCode> {
    let agent = env_var("SPRRW_RAI_AGENT")?;
    let socket = workspace.socket();

    let (_config_dir, config_path) = AgentConfig::Client {
        socket: &socket,
        session,
        mode: flags.mode,
        model: flags.model.as_ref(),
        daybreak: flags.daybreak,
        subagent_model: flags.subagent_model.as_ref(),
        default_goal: flags.default_goal.as_deref(),
        goal_limit: flags.goal_limit,
    }
    .write()?;

    let status = Command::new(agent)
        .env("RAI_CONFIG_PATH", &config_path)
        .status()
        .context("Failed to launch the rai client")?;

    Ok(ExitCode::from(status.code().unwrap_or(1) as u8))
}
