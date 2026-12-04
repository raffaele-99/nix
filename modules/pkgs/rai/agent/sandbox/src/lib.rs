use std::{
    process::Stdio,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use async_trait::async_trait;
use rai_tools::TIMEOUT_PREFIX;
use tokio_util::sync::CancellationToken;

const MAX_BUFFERED: usize = 512 * 1024;

#[derive(Clone, Debug)]
pub struct ExecRequest {
    pub command: String,
    pub timeout: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExecStatus {
    Exited(i32),
    TimedOut(String),
    Aborted,
    Error(String),
    Gone,
}

#[derive(Clone, Debug)]
pub struct ExecOutput {
    pub output: Vec<u8>,
    pub dropped_bytes: u64,
    pub status: ExecStatus,
}

#[derive(Default)]
struct TailBuffer {
    data: Vec<u8>,
    dropped: u64,
}

impl TailBuffer {
    fn push(&mut self, bytes: &[u8]) {
        self.data.extend_from_slice(bytes);
        if self.data.len() > 2 * MAX_BUFFERED {
            let excess = self.data.len() - MAX_BUFFERED;
            self.data.drain(..excess);
            self.dropped += excess as u64;
        }
    }

    fn finish(mut self, status: ExecStatus) -> ExecOutput {
        if self.data.len() > MAX_BUFFERED {
            let excess = self.data.len() - MAX_BUFFERED;
            self.data.drain(..excess);
            self.dropped += excess as u64;
        }
        ExecOutput {
            output: self.data,
            dropped_bytes: self.dropped,
            status,
        }
    }
}

#[async_trait]
pub trait Sandbox: Send + Sync {
    async fn exec(&self, req: ExecRequest, cancel: CancellationToken) -> ExecOutput;
}

pub struct DockerSandbox {
    container: String,
    next_id: AtomicU64,
    closed: CancellationToken,
}

impl DockerSandbox {
    pub async fn connect(container: &str) -> std::io::Result<DockerSandbox> {
        let inspect = tokio::process::Command::new("docker")
            .args(["inspect", "-f", "{{.State.Running}}", container])
            .output()
            .await?;
        if !inspect.status.success()
            || String::from_utf8_lossy(&inspect.stdout).trim() != "true"
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                format!("sandbox container {container} is not running"),
            ));
        }

        let closed = CancellationToken::new();
        let wait_closed = closed.clone();
        let wait_container = container.to_string();
        tokio::spawn(async move {
            let _ = tokio::process::Command::new("docker")
                .args(["wait", &wait_container])
                .output()
                .await;
            wait_closed.cancel();
        });

        Ok(DockerSandbox {
            container: container.to_string(),
            next_id: AtomicU64::new(1),
            closed,
        })
    }

    pub fn closed(&self) -> CancellationToken {
        self.closed.clone()
    }

    async fn kill_group(&self, pidfile: &str) {
        for _ in 0..20 {
            let pid = tokio::process::Command::new("docker")
                .args(["exec", self.container.as_str(), "cat", pidfile])
                .output()
                .await;
            if let Ok(out) = pid
                && out.status.success()
                && let Ok(pid) = String::from_utf8_lossy(&out.stdout).trim().parse::<i32>()
            {
                let _ = tokio::process::Command::new("docker")
                    .args([
                        "exec",
                        self.container.as_str(),
                        "bash",
                        "-c",
                        &format!("kill -KILL -- -{pid} 2>/dev/null; kill -KILL {pid} 2>/dev/null"),
                    ])
                    .output()
                    .await;
                let _ = tokio::process::Command::new("docker")
                    .args(["exec", self.container.as_str(), "rm", "-f", pidfile])
                    .output()
                    .await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

fn finish(result: std::io::Result<std::process::Output>, mut buf: TailBuffer) -> ExecOutput {
    match result {
        Ok(out) => {
            buf.push(&out.stdout);
            buf.push(&out.stderr);
            let code = out.status.code().unwrap_or(-1);
            buf.finish(ExecStatus::Exited(code))
        }
        Err(e) => buf.finish(ExecStatus::Error(e.to_string())),
    }
}

#[async_trait]
impl Sandbox for DockerSandbox {
    async fn exec(&self, req: ExecRequest, cancel: CancellationToken) -> ExecOutput {
        let buf = TailBuffer::default();
        if self.closed.is_cancelled() {
            return buf.finish(ExecStatus::Gone);
        }
        if cancel.is_cancelled() {
            return buf.finish(ExecStatus::Aborted);
        }

        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let pidfile = format!("/tmp/rai-exec-{}-{id}.pid", std::process::id());
        let launcher = "import os,sys
try:
    os.setsid()
except OSError:
    try:
        os.setpgid(0, 0)
    except OSError:
        pass
with open(sys.argv[1], \"w\") as f:
    f.write(str(os.getpid()))
os.execvp(sys.argv[2], sys.argv[2:])";

        let timeout = match req.timeout.map(Duration::try_from_secs_f64).transpose() {
            Ok(timeout) => timeout,
            Err(e) => return buf.finish(ExecStatus::Error(format!("invalid timeout: {e}"))),
        };

        let child = tokio::process::Command::new("docker")
            .arg("exec")
            .arg(&self.container)
            .arg("python3")
            .arg("-c")
            .arg(launcher)
            .arg(&pidfile)
            .arg("bash")
            .arg("-c")
            .arg(&req.command)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn();

        let child = match child {
            Ok(child) => child,
            Err(e) => return buf.finish(ExecStatus::Error(e.to_string())),
        };

        let output = child.wait_with_output();
        tokio::pin!(output);

        let status = match timeout {
            Some(timeout) => {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        self.kill_group(&pidfile).await;
                        let _ = tokio::time::timeout(Duration::from_secs(5), output).await;
                        ExecStatus::Aborted
                    }
                    _ = tokio::time::sleep(timeout) => {
                        self.kill_group(&pidfile).await;
                        let _ = tokio::time::timeout(Duration::from_secs(5), output).await;
                        ExecStatus::TimedOut(format!(
                            "{TIMEOUT_PREFIX} after {}s",
                            timeout.as_secs_f64()
                        ))
                    }
                    result = &mut output => return finish(result, buf),
                }
            }
            None => {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        self.kill_group(&pidfile).await;
                        let _ = tokio::time::timeout(Duration::from_secs(5), output).await;
                        ExecStatus::Aborted
                    }
                    result = &mut output => return finish(result, buf),
                }
            }
        };

        buf.finish(status)
    }
}

pub const NO_SANDBOX: &str = "This workspace has no sandbox";

pub struct NullSandbox;

#[async_trait]
impl Sandbox for NullSandbox {
    async fn exec(&self, _req: ExecRequest, _cancel: CancellationToken) -> ExecOutput {
        TailBuffer::default().finish(ExecStatus::Error(NO_SANDBOX.to_string()))
    }
}

pub struct StubSandbox {
    pub respond: Box<dyn Fn(&ExecRequest) -> (String, i32) + Send + Sync>,
}

#[async_trait]
impl Sandbox for StubSandbox {
    async fn exec(&self, req: ExecRequest, cancel: CancellationToken) -> ExecOutput {
        if cancel.is_cancelled() {
            return TailBuffer::default().finish(ExecStatus::Aborted);
        }
        let (out, code) = (self.respond)(&req);
        let mut buf = TailBuffer::default();
        buf.push(out.as_bytes());
        buf.finish(ExecStatus::Exited(code))
    }
}
