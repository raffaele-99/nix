use std::{
    env,
    fs::{self, File},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    path::PathBuf,
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::json;
use tempfile::tempdir;

use crate::{
    client::hold_connection,
    config::{self, SandboxConfig},
    flags::Mode,
    project_config::{self, Project},
    prompt::{subagent_system_prompt, system_prompt},
    sandbox, signals,
    workspace::{self, Profile, Workspace},
};

pub const SUBCOMMAND: &str = "__serve";
const PLAN_ENV: &str = "RAI_SUPERVISOR_PLAN";
const LOCK_FD: i32 = 3;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const RESTART_MIN: Duration = Duration::from_secs(1);
const RESTART_MAX: Duration = Duration::from_secs(30);
const HEALTHY_RUN: Duration = Duration::from_secs(60);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SupervisorPlan {
    workspace: String,
    dir: PathBuf,
    cwd: Option<PathBuf>,
    profile: Profile,
    user_config: PathBuf,
    sandbox: SandboxConfig,
}

struct Shared {
    mode: Mode,
    child: Option<sandbox::Running>,
    started: Instant,
    delay: Duration,
    next: Instant,
}

impl Shared {
    fn new(mode: Mode) -> Shared {
        Shared {
            mode,
            child: None,
            started: Instant::now(),
            delay: RESTART_MIN,
            next: Instant::now(),
        }
    }

    fn id(&self) -> &'static str {
        self.mode.shared_id()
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
        match sandbox::spawn(workspace, self.id(), self.mode, config) {
            Ok(sandbox) => self.child = Some(sandbox),
            Err(e) => {
                eprintln!("{e}");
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
    server_lock: File,
    project: &Project,
    sandbox: &SandboxConfig,
) -> Result<UnixStream, String> {
    let user_config = config::path()?;

    let snapshot = workspace.project_config_snapshot();
    fs::write(&snapshot, project_config::snapshot(project))
        .map_err(|e| format!("Failed to write {}: {e}", snapshot.display()))?;

    let socket = workspace.socket();
    let _ = fs::remove_file(&socket);

    let plan = serde_json::to_string(&SupervisorPlan {
        workspace: workspace.name.clone(),
        dir: workspace.dir.clone(),
        cwd: workspace.cwd.clone(),
        profile: workspace.profile,
        user_config,
        sandbox: sandbox.clone(),
    })
    .expect("Failed to serialize supervisor plan");

    let log_path = workspace.log_file();
    let log = File::create(&log_path)
        .map_err(|e| format!("Failed to create {}: {e}", log_path.display()))?;
    let log_err = log
        .try_clone()
        .map_err(|e| format!("Failed to clone log handle: {e}"))?;

    let exe = env::current_exe().map_err(|e| format!("Failed to find own executable: {e}"))?;
    let fd = server_lock.as_raw_fd();

    let mut cmd = Command::new(exe);
    cmd.arg(SUBCOMMAND)
        .env(PLAN_ENV, plan)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(log_err);

    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            let res = if fd == LOCK_FD {
                libc::fcntl(fd, libc::F_SETFD, 0)
            } else {
                libc::dup2(fd, LOCK_FD)
            };
            if res == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to start rai server: {e}"))?;
    drop(server_lock);

    let deadline = Instant::now() + STARTUP_TIMEOUT;
    loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|e| format!("Failed to poll rai server: {e}"))?
        {
            return Err(format!(
                "rai server exited during startup ({status}), see {}",
                log_path.display()
            ));
        }

        if let Some(hold) = hold_connection(&socket) {
            return Ok(hold);
        }

        if Instant::now() > deadline {
            return Err(format!(
                "Timed out waiting for the rai server, see {}",
                log_path.display()
            ));
        }

        sleep(Duration::from_millis(50));
    }
}

pub fn run() -> Result<(), String> {
    let lock = unsafe { File::from_raw_fd(LOCK_FD) };
    unsafe { libc::fcntl(lock.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };

    let plan: SupervisorPlan = serde_json::from_str(
        &env::var(PLAN_ENV).map_err(|_| format!("{PLAN_ENV} is not set"))?,
    )
    .map_err(|e| format!("Invalid supervisor plan: {e}"))?;

    signals::install();

    let workspace = Workspace {
        name: plan.workspace,
        dir: plan.dir,
        cwd: plan.cwd,
        profile: plan.profile,
    };

    let project = project_config::load_snapshot(&workspace.project_config_snapshot())?;
    let models = project
        .config
        .as_ref()
        .and_then(|c| c.models_list.as_ref())
        .map(|list| list.to_vec());

    let agent = env::var("SPRRW_RAI_AGENT").map_err(|_| "SPRRW_RAI_AGENT is not set")?;
    let pi_bridge =
        env::var("SPRRW_RAI_PI_BRIDGE").map_err(|_| "SPRRW_RAI_PI_BRIDGE is not set")?;
    let pins = workspace::pins_file()?;
    let bx = match workspace.profile.web_search() {
        true => Some(env::var("SPRRW_RAI_BX").map_err(|_| "SPRRW_RAI_BX is not set")?),
        false => None,
    };

    let config_dir = tempdir().map_err(|e| format!("Failed to create config dir: {e}"))?;
    let config_path = config_dir.path().join("config.json");
    let config = json!({
        "role": "server",
        "workspace": workspace.name.clone(),
        "system_prompt": system_prompt(
            workspace.profile,
            workspace.cwd.is_some(),
            project.agents_md.as_deref(),
        ),
        "subagent_system_prompt": subagent_system_prompt(
            workspace.profile,
            workspace.cwd.is_some(),
            project.agents_md.as_deref(),
        ),
        "pi_bridge": pi_bridge.clone(),
        "bash": workspace.profile.sandboxed(),
        "web_search": bx.clone(),
        "subagents": workspace.profile.subagents(),
        "models": models,
        "db_path": workspace.db_dir().join("rai.db"),
        "sandbox_dir": workspace.sandboxes_dir(),
        "pins_path": pins.clone(),
        "socket_path": workspace.socket(),
        "user_config_path": plan.user_config.clone(),
    });
    fs::write(&config_path, config.to_string())
        .map_err(|e| format!("Failed to write server config: {e}"))?;

    let mut cmd = Command::new(agent);
    cmd.env("RAI_CONFIG_PATH", &config_path)
        .env_remove(PLAN_ENV)
        .stdin(Stdio::null());

    let mut shared: Vec<Shared> = if workspace.cwd.is_some() {
        Mode::SHARED.into_iter().map(Shared::new).collect()
    } else {
        vec![]
    };
    for sandbox in &mut shared {
        sandbox.tick(&workspace, &plan.sandbox);
    }

    let mut server = match cmd.spawn() {
        Ok(server) => server,
        Err(e) => {
            for sandbox in &mut shared {
                sandbox.stop(&workspace);
            }
            return Err(format!("Failed to start server sandbox: {e}"));
        }
    };

    loop {
        match server.try_wait() {
            Ok(Some(status)) => {
                eprintln!("rai server exited ({status})");
                break;
            }
            Ok(None) => {}
            Err(e) => {
                eprintln!("Failed to poll server sandbox: {e}");
                break;
            }
        }

        if signals::stopped() {
            unsafe { libc::kill(server.id() as i32, libc::SIGTERM) };
            let _ = server.wait();
            break;
        }

        for sandbox in &mut shared {
            sandbox.tick(&workspace, &plan.sandbox);
        }

        sleep(Duration::from_millis(100));
    }

    for sandbox in &mut shared {
        sandbox.stop(&workspace);
    }
    let _ = fs::remove_file(workspace.socket());
    drop(lock);
    Ok(())
}
