use std::{path::PathBuf, sync::Mutex, thread::JoinHandle};

use rai_protocol::Event;
use rai_tree::Store;
use tokio::sync::{broadcast, mpsc, oneshot};

type Job = Box<dyn FnOnce(&Store) + Send>;

#[derive(Clone)]
pub struct Writer {
    tx: mpsc::UnboundedSender<Job>,
    events: broadcast::Sender<Event>,
}

impl Writer {
    pub fn spawn(store: Store, events: broadcast::Sender<Event>) -> (Writer, JoinHandle<()>) {
        let (tx, mut rx) = mpsc::unbounded_channel::<Job>();
        let handle = std::thread::spawn(move || {
            while let Some(job) = rx.blocking_recv() {
                job(&store);
            }
        });
        (Writer { tx, events }, handle)
    }

    pub async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Store) -> Result<(T, Vec<Event>), String> + Send + 'static,
    ) -> Result<T, String> {
        let (reply, rx) = oneshot::channel();
        let events = self.events.clone();
        let job: Job = Box::new(move |store| {
            let result = f(store).map(|(value, emitted)| {
                for event in emitted {
                    let _ = events.send(event);
                }
                value
            });
            let _ = reply.send(result);
        });
        self.tx
            .send(job)
            .map_err(|_| "writer is gone".to_string())?;
        rx.await.map_err(|_| "writer is gone".to_string())?
    }
}

pub struct ReadPool {
    path: PathBuf,
    conns: Mutex<Vec<Store>>,
}

impl ReadPool {
    pub fn new(path: PathBuf) -> ReadPool {
        ReadPool {
            path,
            conns: Mutex::new(vec![]),
        }
    }

    pub fn with<T>(&self, f: impl FnOnce(&Store) -> Result<T, String>) -> Result<T, String> {
        let store = match self.conns.lock().unwrap().pop() {
            Some(s) => s,
            None => Store::open(&self.path)?,
        };
        let result = f(&store);
        self.conns.lock().unwrap().push(store);
        result
    }
}
