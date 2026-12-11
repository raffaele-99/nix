use std::{
    fs::{self, File, TryLockError},
    os::unix::net::UnixStream,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::{
    agent_config::AgentConfig,
    config::SandboxConfig,
    env_var,
    flags::Shared,
    process,
    project_config::{self, Project},
    prompt::{Role, system_prompt},
    sandbox, signals,
    socket::hold_connection,
    workspace::Workspace,
};

pub const SUBCOMMAND: &str = "__serve";
const PLAN_ENV: &str = "RAI_SUPERVISOR_PLAN";
const RESTART_MIN: Duration = Duration::from_secs(1);
const RESTART_MAX: Duration = Duration::from_secs(30);
const HEALTHY_RUN: Duration = Duration::from_secs(60);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan<W, S> {
    workspace: W,
    user_config: PathBuf,
    sandbox: S,
}

struct SharedSandbox {
    mode: Shared,
    child: Option<sandbox::Running>,
    started: Instant,
    delay: Duration,
    next: Instant,
}

impl SharedSandbox {
    fn new(mode: Shared) -> SharedSandbox {
        SharedSandbox {
            mode,
            child: None,
            started: Instant::now(),
            delay: RESTART_MIN,
            next: Instant::now(),
        }
    }

    fn id(&self) -> &'static str {
        self.mode.id()
    }

    fn tick(&mut self, workspace: &Workspace, config: &SandboxConfig) {
        if let Some(sandbox) = &mut self.child {
            match sandbox.child.try_wait() {
                Ok(None) => return,
                Ok(Some(status)) => eprintln!("sandbox {} exited ({status})", self.id()),
                Err(e) => eprintln!("Failed to poll sandbox {}: {e}", self.id()),
            }
            self.child = None;
            self.delay = if self.started.elapsed() > HEALTHY_RUN {
                RESTART_MIN
            } else {
                (self.delay * 2).min(RESTART_MAX)
            };
            self.next = Instant::now() + self.delay;
            return;
        }

        if Instant::now() < self.next {
            return;
        }

        self.started = Instant::now();
        match sandbox::spawn(workspace, self.id(), Some(self.mode), config) {
            Ok(sandbox) => self.child = Some(sandbox),
            Err(e) => {
                eprintln!("{e:#}");
                self.delay = (self.delay * 2).min(RESTART_MAX);
                self.next = Instant::now() + self.delay;
            }
        }
    }

    fn stop(&mut self, workspace: &Workspace) {
        if let Some(sandbox) = &mut self.child {
            sandbox::terminate(sandbox);
        }
        sandbox::cleanup(workspace, self.id());
    }
}

pub fn spawn(
    workspace: &Workspace,
    project: &Project,
    sandbox: &SandboxConfig,
) -> Result<UnixStream> {
    let user_config = workspace.user_config()?;

    project_config::save_snapshot(&workspace.project_config_snapshot(), project)?;

    let socket = workspace.socket();
    let _ = fs::remove_file(&socket);

    let log_path = workspace.log_file();
    let log = File::create(&log_path)
        .with_context(|| format!("Failed to create {}", log_path.display()))?;
    let log_err = log.try_clone().context("Failed to clone log handle")?;

    let mut child = process::spawn_detached(
        SUBCOMMAND,
        PLAN_ENV,
        &Plan {
            workspace,
            user_config,
            sandbox,
        },
        log,
        log_err,
    )
    .context("Failed to start rai server")?;

    process::wait_until(&mut child, "rai server", &log_path, || {
        hold_connection(&socket)
    })
}

pub fn run() -> Result<()> {
    let raw = env_var(PLAN_ENV)?;
    let Plan {
        workspace,
        user_config,
        sandbox,
    }: Plan<Workspace, SandboxConfig> =
        serde_json::from_str(&raw).context("Invalid supervisor plan")?;

    let lock = workspace.server_lock()?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => bail!("rai server is already running"),
        Err(TryLockError::Error(e)) => return Err(e).context("Failed to take the server lock"),
    }

    signals::install();

    let project = project_config::load_snapshot(&workspace.project_config_snapshot())?;
    let bx = match workspace.profile.web_search() {
        true => Some(env_var("SPRRW_RAI_BX")?),
        false => None,
    };
    let pins_path = workspace.state_file("openrouter-pins.json")?;
    let usage_path = workspace.state_file("usage.json")?;

    let (_config_dir, config_path) = AgentConfig::Server {
        workspace: &workspace.name,
        system_prompt: system_prompt(&workspace, Role::Main, project.agents_md.as_deref()),
        subagent_system_prompt: system_prompt(
            &workspace,
            Role::Subagent,
            project.agents_md.as_deref(),
        ),
        pi_bridge: env_var("SPRRW_RAI_PI_BRIDGE")?,
        bash: workspace.profile.sandboxed(),
        web_search: bx,
        subagents: workspace.profile.subagents(),
        models: project
            .config
            .as_ref()
            .and_then(|c| c.models_list.as_deref()),
        db_path: workspace.db_dir().join("rai.db"),
        sandbox_dir: workspace.sandboxes_dir(),
        pins_path,
        socket_path: workspace.socket(),
        user_config_path: user_config,
    }
    .write()?;

    let mut shared: Vec<SharedSandbox> = match workspace.cwd {
        Some(_) => Shared::ALL.into_iter().map(SharedSandbox::new).collect(),
        None => vec![],
    };
    for s in &mut shared {
        s.tick(&workspace, &sandbox);
    }

    let result = Command::new(env_var("SPRRW_RAI_AGENT")?)
        .env("RAI_CONFIG_PATH", &config_path)
        .env("RAI_USAGE_FILE", &usage_path)
        .env_remove(PLAN_ENV)
        .stdin(Stdio::null())
        .spawn()
        .context("Failed to start rai server")
        .map(|mut server| {
            process::supervise(&mut server, "rai server", || {
                for s in &mut shared {
                    s.tick(&workspace, &sandbox);
                }
            });
        });

    for s in &mut shared {
        s.stop(&workspace);
    }
    if result.is_ok() {
        let _ = fs::remove_file(workspace.socket());
    }
    drop(lock);
    result
}
