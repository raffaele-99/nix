use std::{
    fs::File,
    io::Read,
    process::{Child, Stdio},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    config::SandboxConfig,
    env_var, process, sandbox, signals,
    workspace::Workspace,
};

pub const SUBCOMMAND: &str = "__sandbox";
const PLAN_ENV: &str = "RAI_SANDBOX_PLAN";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan<W, S> {
    workspace: W,
    id: String,
    sandbox: S,
}

pub struct Session {
    pub id: String,
    child: Child,
}

impl Session {
    pub fn start(workspace: &Workspace, sandbox: &SandboxConfig) -> Result<Session> {
        let id = new_id()?;
        let child = process::spawn_detached(
            SUBCOMMAND,
            PLAN_ENV,
            &Plan {
                workspace,
                id: id.clone(),
                sandbox,
            },
            Stdio::null(),
            workspace.open_tools_log()?,
        )
        .context("Failed to start session sandbox")?;
        Ok(Session { id, child })
    }

    pub fn wait_ready(&mut self, workspace: &Workspace) -> Result<()> {
        sandbox::wait_ready(workspace, &self.id, &mut self.child)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        process::terminate(&mut self.child);
    }
}

fn new_id() -> Result<String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .context("Failed to generate session id")?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub fn run() -> Result<()> {
    let raw = env_var(PLAN_ENV)?;
    let Plan {
        workspace,
        id,
        sandbox,
    }: Plan<Workspace, SandboxConfig> =
        serde_json::from_str(&raw).context("Invalid sandbox plan")?;

    signals::install();

    let result = sandbox::spawn(&workspace, &id, None, &sandbox).map(|mut running| {
        process::supervise(&mut running.child, &format!("session sandbox {id}"), || {});
        if signals::stopped() {
            sandbox::terminate(&mut running);
        }
    });
    sandbox::cleanup(&workspace, &id);
    result
}
