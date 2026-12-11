use std::{
    env, io,
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::{signals, workspace};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const STARTUP_POLL: Duration = Duration::from_millis(50);
const SUPERVISE_POLL: Duration = Duration::from_millis(100);

pub fn spawn_detached(
    subcommand: &str,
    plan_env: &str,
    plan: &impl Serialize,
    stdout: impl Into<Stdio>,
    stderr: impl Into<Stdio>,
) -> Result<Child> {
    let mut cmd = Command::new(env::current_exe().context("Failed to find own executable")?);
    cmd.arg(subcommand)
        .env(plan_env, serde_json::to_string(plan)?)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr);
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(cmd.spawn()?)
}

pub fn wait_until<T>(
    child: &mut Child,
    what: &str,
    log: &Path,
    mut ready: impl FnMut() -> Option<T>,
) -> Result<T> {
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    loop {
        if let Some(status) = child
            .try_wait()
            .with_context(|| format!("Failed to poll the {what}"))?
        {
            bail!(
                "The {what} exited before it was ready ({status}), {}",
                workspace::log_tail(log)
            );
        }
        if let Some(value) = ready() {
            return Ok(value);
        }
        if Instant::now() > deadline {
            bail!(
                "Timed out waiting for the {what}, {}",
                workspace::log_tail(log)
            );
        }
        sleep(STARTUP_POLL);
    }
}

pub fn supervise(child: &mut Child, what: &str, mut tick: impl FnMut()) {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                eprintln!("{what} exited ({status})");
                return;
            }
            Ok(None) => {}
            Err(e) => {
                eprintln!("Failed to poll {what}: {e}");
                return;
            }
        }
        if signals::stopped() {
            terminate(child);
            return;
        }
        tick();
        sleep(SUPERVISE_POLL);
    }
}

pub fn terminate(child: &mut Child) {
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let _ = child.wait();
}
