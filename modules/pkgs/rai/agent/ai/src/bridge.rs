use std::{
    collections::HashMap,
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdout, Command},
    sync::{mpsc, oneshot},
};

use crate::{AssistantMessage, Daybreak, EndpointRow, ModelInfo};

const READY_TIMEOUT: Duration = Duration::from_secs(120);

pub enum StreamEvent {
    Partial(AssistantMessage),
    Done(AssistantMessage),
    Failed(String),
}

pub struct StreamRequest<'a> {
    pub model: &'a str,
    pub context: Value,
    pub reasoning: &'a str,
    pub session_id: &'a str,
    /// OpenRouter endpoint tag this request is pinned to, if any.
    pub pin: Option<&'a str>,
    pub daybreak: Option<Daybreak>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Incoming {
    Ready { models: Vec<ModelInfo> },
    Fatal { error: String },
    Partial { id: u64, message: Value },
    Done { id: u64, message: Value },
    Endpoints { id: u64, rows: Vec<EndpointRow> },
    Failed { id: u64, error: String },
}

#[derive(Default)]
struct Pending {
    exited: bool,
    streams: HashMap<u64, mpsc::UnboundedSender<StreamEvent>>,
    endpoints: HashMap<u64, oneshot::Sender<Result<Vec<EndpointRow>, String>>>,
}

#[derive(Clone)]
struct Process {
    input: mpsc::UnboundedSender<String>,
    pending: Arc<Mutex<Pending>>,
}

impl Process {
    fn alive(&self) -> bool {
        !self.pending.lock().unwrap().exited
    }
}

struct Inner {
    program: PathBuf,
    process: tokio::sync::Mutex<Option<Process>>,
    models: Mutex<Vec<ModelInfo>>,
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
        let _ = self
            .input
            .send(json!({"type": "abort", "id": self.id}).to_string());
    }
}

impl Bridge {
    pub async fn start(program: PathBuf) -> Result<Bridge, String> {
        let bridge = Bridge {
            inner: Arc::new(Inner {
                program,
                process: tokio::sync::Mutex::new(None),
                models: Mutex::new(vec![]),
                next_id: AtomicU64::new(1),
            }),
        };
        bridge.process().await?;
        Ok(bridge)
    }

    pub fn models(&self) -> Vec<ModelInfo> {
        self.inner.models.lock().unwrap().clone()
    }

    pub fn model(&self, key: &str) -> Result<ModelInfo, String> {
        self.inner
            .models
            .lock()
            .unwrap()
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
        let (process, models) = spawn(&self.inner.program).await?;
        *self.inner.models.lock().unwrap() = models;
        *current = Some(process.clone());
        Ok(process)
    }

    pub async fn stream(&self, request: StreamRequest<'_>) -> Result<Stream, String> {
        let process = self.process().await?;
        let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, events) = mpsc::unbounded_channel();
        {
            let mut pending = process.pending.lock().unwrap();
            if pending.exited {
                return Err("pi bridge exited; see the server log".to_string());
            }
            pending.streams.insert(id, tx);
        }

        let line = json!({
            "type": "stream",
            "id": id,
            "model": request.model,
            "context": request.context,
            "reasoning": request.reasoning,
            "sessionId": request.session_id,
            "pin": request.pin,
            "daybreak": request.daybreak,
        })
        .to_string();
        if process.input.send(line).is_err() {
            process.pending.lock().unwrap().streams.remove(&id);
            return Err("pi bridge exited; see the server log".to_string());
        }

        Ok(Stream {
            events,
            id,
            input: process.input,
        })
    }

    pub async fn endpoints(&self, model: &str) -> Result<Vec<EndpointRow>, String> {
        let process = self.process().await?;
        let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = process.pending.lock().unwrap();
            if pending.exited {
                return Err("pi bridge exited; see the server log".to_string());
            }
            pending.endpoints.insert(id, tx);
        }

        let line = json!({"type": "endpoints", "id": id, "model": model}).to_string();
        if process.input.send(line).is_err() {
            process.pending.lock().unwrap().endpoints.remove(&id);
            return Err("pi bridge exited; see the server log".to_string());
        }

        rx.await
            .map_err(|_| "pi bridge exited; see the server log".to_string())?
    }
}

async fn spawn(program: &PathBuf) -> Result<(Process, Vec<ModelInfo>), String> {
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

    let pending = Arc::new(Mutex::new(Pending::default()));
    tokio::spawn(read_loop(child, lines, pending.clone()));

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

async fn read_loop(
    mut child: Child,
    mut lines: Lines<BufReader<ChildStdout>>,
    pending: Arc<Mutex<Pending>>,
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
        let (id, event, last) = match serde_json::from_str::<Incoming>(&line) {
            Ok(Incoming::Partial { id, message }) => {
                (id, StreamEvent::Partial(AssistantMessage(message)), false)
            }
            Ok(Incoming::Done { id, message }) => {
                (id, StreamEvent::Done(AssistantMessage(message)), true)
            }
            Ok(Incoming::Endpoints { id, rows }) => {
                let sender = pending.lock().unwrap().endpoints.remove(&id);
                if let Some(sender) = sender {
                    let _ = sender.send(Ok(rows));
                }
                continue;
            }
            Ok(Incoming::Failed { id, error }) => {
                let endpoints = pending.lock().unwrap().endpoints.remove(&id);
                match endpoints {
                    Some(sender) => {
                        let _ = sender.send(Err(error));
                    }
                    None => {
                        let stream = pending.lock().unwrap().streams.remove(&id);
                        if let Some(sender) = stream {
                            let _ = sender.send(StreamEvent::Failed(error));
                        }
                    }
                }
                continue;
            }
            Ok(Incoming::Ready { .. } | Incoming::Fatal { .. }) => continue,
            Err(e) => {
                eprintln!("pi bridge: invalid output ({e}): {line}");
                continue;
            }
        };
        let mut pending = pending.lock().unwrap();
        let sender = if last {
            pending.streams.remove(&id)
        } else {
            pending.streams.get(&id).cloned()
        };
        if let Some(sender) = sender {
            let _ = sender.send(event);
        }
    }

    let _ = child.start_kill();
    let reason = match child.wait().await {
        Ok(status) => format!("pi bridge exited ({status}); see the server log"),
        Err(e) => format!("pi bridge exited ({e}); see the server log"),
    };
    eprintln!("{reason}");

    let (streams, endpoints) = {
        let mut pending = pending.lock().unwrap();
        pending.exited = true;
        (
            std::mem::take(&mut pending.streams),
            std::mem::take(&mut pending.endpoints),
        )
    };
    for (_, sender) in streams {
        let _ = sender.send(StreamEvent::Failed(reason.clone()));
    }
    for (_, sender) in endpoints {
        let _ = sender.send(Err(reason.clone()));
    }
}
