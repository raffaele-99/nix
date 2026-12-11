use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdout, Command},
    sync::{mpsc, oneshot, watch},
};

use crate::{AssistantMessage, Daybreak, EndpointRow, ModelInfo, Thinking, UsageInfo};

const READY_TIMEOUT: Duration = Duration::from_secs(120);
const EXITED: &str = "pi bridge exited; see the server log";

pub enum StreamEvent {
    Partial(AssistantMessage),
    Done(AssistantMessage),
    Failed(String),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamRequest<'a> {
    pub model: &'a str,
    pub context: Value,
    pub reasoning: Thinking,
    pub session_id: &'a str,
    pub pin: Option<&'a str>,
    pub daybreak: Option<Daybreak>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Outgoing<'a> {
    Stream {
        id: u64,
        #[serde(flatten)]
        request: &'a StreamRequest<'a>,
    },
    Endpoints {
        id: u64,
        model: &'a str,
    },
    Usage {
        id: u64,
        model: &'a str,
    },
    Abort {
        id: u64,
    },
}

impl Outgoing<'_> {
    fn line(&self) -> String {
        serde_json::to_string(self).expect("outgoing bridge messages serialize")
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Incoming {
    Ready { models: Vec<ModelInfo> },
    Models { models: Vec<ModelInfo> },
    Fatal { error: String },
    Partial { id: u64, message: Value },
    Done { id: u64, message: Value },
    Endpoints { id: u64, rows: Vec<EndpointRow> },
    Usage { id: u64, info: Option<UsageInfo> },
    Failed { id: u64, error: String },
}

enum Reply {
    Stream(mpsc::UnboundedSender<StreamEvent>),
    Endpoints(oneshot::Sender<Result<Vec<EndpointRow>, String>>),
    Usage(oneshot::Sender<Result<Option<UsageInfo>, String>>),
}

impl Reply {
    fn fail(self, error: String) {
        match self {
            Reply::Stream(tx) => {
                let _ = tx.send(StreamEvent::Failed(error));
            }
            Reply::Endpoints(tx) => {
                let _ = tx.send(Err(error));
            }
            Reply::Usage(tx) => {
                let _ = tx.send(Err(error));
            }
        }
    }
}

#[derive(Default)]
struct Pending {
    exited: bool,
    replies: HashMap<u64, Reply>,
}

#[derive(Clone)]
struct Process {
    input: mpsc::UnboundedSender<String>,
    pending: Shared,
}

type Shared = Arc<Mutex<Pending>>;

fn take(pending: &Shared, id: u64) -> Option<Reply> {
    pending.lock().unwrap().replies.remove(&id)
}

impl Process {
    fn alive(&self) -> bool {
        !self.pending.lock().unwrap().exited
    }
}

struct Inner {
    program: PathBuf,
    process: tokio::sync::Mutex<Option<Process>>,
    models: watch::Sender<Vec<ModelInfo>>,
    next_id: AtomicU64,
}

#[derive(Clone)]
pub struct Bridge {
    inner: Arc<Inner>,
}

pub struct Stream {
    pub events: mpsc::UnboundedReceiver<StreamEvent>,
    id: u64,
    input: mpsc::UnboundedSender<String>,
}

impl Stream {
    pub fn abort(&self) {
        let _ = self.input.send(Outgoing::Abort { id: self.id }.line());
    }
}

impl Bridge {
    pub async fn start(program: PathBuf) -> Result<Bridge, String> {
        let bridge = Bridge {
            inner: Arc::new(Inner {
                program,
                process: tokio::sync::Mutex::new(None),
                models: watch::channel(vec![]).0,
                next_id: AtomicU64::new(1),
            }),
        };
        bridge.process().await?;
        Ok(bridge)
    }

    pub fn models(&self) -> Vec<ModelInfo> {
        self.inner.models.borrow().clone()
    }

    pub fn subscribe_models(&self) -> watch::Receiver<Vec<ModelInfo>> {
        self.inner.models.subscribe()
    }

    pub fn model(&self, key: &str) -> Result<ModelInfo, String> {
        self.inner
            .models
            .borrow()
            .iter()
            .find(|m| m.key() == key)
            .cloned()
            .ok_or_else(|| format!("Unknown model '{key}'"))
    }

    async fn process(&self) -> Result<Process, String> {
        let mut current = self.inner.process.lock().await;
        if let Some(process) = current.as_ref().filter(|p| p.alive()) {
            return Ok(process.clone());
        }
        let (process, models) = spawn(&self.inner.program, self.inner.models.clone()).await?;
        self.inner.models.send_replace(models);
        *current = Some(process.clone());
        Ok(process)
    }

    async fn send(
        &self,
        reply: Reply,
        message: impl FnOnce(u64) -> String,
    ) -> Result<(u64, Process), String> {
        let process = self.process().await?;
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        {
            let mut pending = process.pending.lock().unwrap();
            if pending.exited {
                return Err(EXITED.to_string());
            }
            pending.replies.insert(id, reply);
        }
        if process.input.send(message(id)).is_err() {
            take(&process.pending, id);
            return Err(EXITED.to_string());
        }
        Ok((id, process))
    }

    pub async fn stream(&self, request: StreamRequest<'_>) -> Result<Stream, String> {
        let (tx, events) = mpsc::unbounded_channel();
        let (id, process) = self
            .send(Reply::Stream(tx), |id| {
                Outgoing::Stream {
                    id,
                    request: &request,
                }
                .line()
            })
            .await?;
        Ok(Stream {
            events,
            id,
            input: process.input,
        })
    }

    pub async fn endpoints(&self, model: &str) -> Result<Vec<EndpointRow>, String> {
        let (tx, rx) = oneshot::channel();
        self.send(Reply::Endpoints(tx), |id| {
            Outgoing::Endpoints { id, model }.line()
        })
        .await?;
        rx.await.map_err(|_| EXITED.to_string())?
    }

    pub async fn usage(&self, model: &str) -> Result<Option<UsageInfo>, String> {
        let (tx, rx) = oneshot::channel();
        self.send(Reply::Usage(tx), |id| Outgoing::Usage { id, model }.line())
            .await?;
        rx.await.map_err(|_| EXITED.to_string())?
    }
}

async fn spawn(
    program: &Path,
    models_tx: watch::Sender<Vec<ModelInfo>>,
) -> Result<(Process, Vec<ModelInfo>), String> {
    let mut child = Command::new(program)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("Failed to start pi bridge {}: {e}", program.display()))?;

    let mut stdin = child.stdin.take().expect("piped stdin");
    let mut lines = BufReader::new(child.stdout.take().expect("piped stdout")).lines();

    let models = match tokio::time::timeout(READY_TIMEOUT, ready(&mut lines)).await {
        Ok(Ok(models)) => models,
        Ok(Err(e)) => {
            let _ = child.kill().await;
            return Err(e);
        }
        Err(_) => {
            let _ = child.kill().await;
            return Err(format!(
                "pi bridge was not ready within {}s",
                READY_TIMEOUT.as_secs()
            ));
        }
    };

    let (input, mut input_rx) = mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        while let Some(mut line) = input_rx.recv().await {
            line.push('\n');
            if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                break;
            }
        }
    });

    let pending = Shared::default();
    tokio::spawn(read_loop(child, lines, pending.clone(), models_tx));

    Ok((Process { input, pending }, models))
}

async fn ready(lines: &mut Lines<BufReader<ChildStdout>>) -> Result<Vec<ModelInfo>, String> {
    loop {
        let line = lines
            .next_line()
            .await
            .map_err(|e| format!("Failed to read from pi bridge: {e}"))?
            .ok_or("pi bridge exited before it was ready; see the server log")?;
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Incoming>(&line) {
            Ok(Incoming::Ready { models }) => return Ok(models),
            Ok(Incoming::Fatal { error }) => {
                return Err(format!("pi bridge failed to start: {error}"));
            }
            _ => eprintln!("pi bridge: unexpected output before ready: {line}"),
        }
    }
}

fn message(value: Value) -> Result<AssistantMessage, String> {
    serde_json::from_value(value).map_err(|e| format!("pi bridge sent an invalid message: {e}"))
}

fn deliver(pending: &Shared, id: u64, event: StreamEvent) {
    let last = !matches!(event, StreamEvent::Partial(_));
    let tx = {
        let mut pending = pending.lock().unwrap();
        let Some(Reply::Stream(tx)) = pending.replies.get(&id) else {
            return;
        };
        let tx = tx.clone();
        if last {
            pending.replies.remove(&id);
        }
        tx
    };
    let _ = tx.send(event);
}

async fn read_loop(
    mut child: Child,
    mut lines: Lines<BufReader<ChildStdout>>,
    pending: Shared,
    models: watch::Sender<Vec<ModelInfo>>,
) {
    loop {
        let line = match lines.next_line().await {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(e) => {
                eprintln!("pi bridge: failed to read output: {e}");
                break;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Incoming>(&line) {
            Ok(Incoming::Partial { id, message: m }) => deliver(
                &pending,
                id,
                message(m).map_or_else(StreamEvent::Failed, StreamEvent::Partial),
            ),
            Ok(Incoming::Done { id, message: m }) => deliver(
                &pending,
                id,
                message(m).map_or_else(StreamEvent::Failed, StreamEvent::Done),
            ),
            Ok(Incoming::Endpoints { id, rows }) => {
                if let Some(Reply::Endpoints(tx)) = take(&pending, id) {
                    let _ = tx.send(Ok(rows));
                }
            }
            Ok(Incoming::Usage { id, info }) => {
                if let Some(Reply::Usage(tx)) = take(&pending, id) {
                    let _ = tx.send(Ok(info));
                }
            }
            Ok(Incoming::Failed { id, error }) => {
                if let Some(reply) = take(&pending, id) {
                    reply.fail(error);
                }
            }
            Ok(Incoming::Models { models: list }) => {
                models.send_if_modified(|current| {
                    let changed = *current != list;
                    if changed {
                        *current = list;
                    }
                    changed
                });
            }
            Ok(Incoming::Ready { .. } | Incoming::Fatal { .. }) => {}
            Err(e) => eprintln!("pi bridge: invalid output ({e}): {line}"),
        }
    }

    let _ = child.start_kill();
    let reason = match child.wait().await {
        Ok(status) => format!("pi bridge exited ({status}); see the server log"),
        Err(e) => format!("pi bridge exited ({e}); see the server log"),
    };
    eprintln!("{reason}");

    let replies = {
        let mut pending = pending.lock().unwrap();
        pending.exited = true;
        std::mem::take(&mut pending.replies)
    };
    for reply in replies.into_values() {
        reply.fail(reason.clone());
    }
}
