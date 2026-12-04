mod complete;
mod goal;
mod pins;
mod sandboxes;
mod server;
mod subagent;
mod writer;

use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use rai_agent::{
    Agent, Outcome, RunContext, SANDBOX_GONE, ToolEnd, Tools, TurnStore, bash, task::Spawner,
};
use goal::{Goals, Next};
use rai_ai::{Bridge, Daybreak, EndpointRow, ModelInfo, Pin, SubagentModel, routable};
use rai_protocol::{Completion, CostChange, Event, QueueKind, Queued, SandboxInfo, Submitted};
use rai_sandbox::Sandbox;
use rai_tree::{
    Body, ForkKind, Generation, GenerationState, Node, NodeId, NodeStatus, SandboxMode, Store, UserBash,
    UserPayload, new_id, now_ms,
};
use tokio::sync::{Notify, Semaphore, broadcast};
use tokio_util::sync::CancellationToken;

pub use server::serve;
use pins::Pins;
use sandboxes::SandboxPool;
use subagent::SubagentSpawner;
use writer::{ReadPool, Writer};

const EVENT_CAPACITY: usize = 1024;
const COST_REFRESH_MS: i64 = 24 * 60 * 60 * 1000;
const MAX_TURNS: usize = 200;
const SUBAGENT_MAX_TURNS: usize = 50;
const SUBAGENT_SLOTS: usize = 4;
const OTHER_SESSION: &str =
    "Earlier turns ran in another session sandbox; their files are not available here";

pub type ConnId = u64;

struct Running {
    info: Generation,
    cancel: CancellationToken,
    queue: VecDeque<Queued>,
    accepting: bool,
    goal: bool,
}

impl Running {
    fn take_queue(&mut self) -> Vec<Queued> {
        self.queue.drain(..).collect()
    }
}

struct ModelLaunch {
    model: ModelInfo,
    thinking: String,
    pin: Option<String>,
    daybreak: Option<Daybreak>,
}

#[derive(Clone)]
pub struct LaunchParams {
    pub sandbox: String,
    pub model: String,
    pub thinking: String,
    pub daybreak: Option<Daybreak>,
    pub subagent_model: SubagentModel,
}

struct Launch {
    sandbox: Arc<dyn Sandbox>,
    sandbox_id: String,
    mode: SandboxMode,
    main: ModelLaunch,
    subagent: ModelLaunch,
}

struct Inner {
    workspace: String,
    system_prompt: String,
    subagent_system_prompt: String,
    agent: Agent,
    subagent: Agent,
    forked: Agent,
    subagent_slots: Arc<Semaphore>,
    bridge: Bridge,
    default_model: String,
    allowed: Option<Vec<String>>,
    writer: Writer,
    readers: Arc<ReadPool>,
    events: broadcast::Sender<Event>,
    gens: Mutex<HashMap<String, Running>>,
    sandboxes: Arc<SandboxPool>,
    pins: Mutex<Pins>,
    goals: Mutex<Goals>,
    finished: Notify,
}

#[derive(Clone)]
pub struct Runtime {
    inner: Arc<Inner>,
}

impl Runtime {
    pub fn start(
        db_path: PathBuf,
        sandbox_dir: PathBuf,
        workspace: String,
        system_prompt: String,
        subagent_system_prompt: String,
        tools: Tools,
        bridge: Bridge,
        default_model: String,
        allowed: Option<Vec<String>>,
        pins_path: PathBuf,
    ) -> Result<Runtime, String> {
        let store = Store::open(&db_path)?;
        let recovered = store.recover()?;
        if !recovered.is_empty() {
            eprintln!("recovered {} interrupted node(s)", recovered.len());
        }

        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        let (writer, _thread) = Writer::spawn(store, events.clone());
        let sandboxes = SandboxPool::new(sandbox_dir, events.clone(), tools.bash);
        tokio::spawn(sandboxes.clone().run());

        let subagent_tools = Tools {
            task: false,
            ..tools.clone()
        };
        let forked_tools = tools.clone();
        Ok(Runtime {
            inner: Arc::new(Inner {
                workspace,
                system_prompt,
                subagent_system_prompt,
                agent: Agent {
                    max_turns: MAX_TURNS,
                    tools,
                },
                subagent: Agent {
                    max_turns: SUBAGENT_MAX_TURNS,
                    tools: subagent_tools,
                },
                forked: Agent {
                    max_turns: SUBAGENT_MAX_TURNS,
                    tools: forked_tools,
                },
                subagent_slots: Arc::new(Semaphore::new(SUBAGENT_SLOTS)),
                bridge,
                default_model,
                allowed,
                writer,
                readers: Arc::new(ReadPool::new(db_path)),
                events,
                gens: Mutex::new(HashMap::new()),
                sandboxes,
                pins: Mutex::new(Pins::load(pins_path)),
                goals: Mutex::new(Goals::default()),
                finished: Notify::new(),
            }),
        })
    }

    pub fn workspace(&self) -> &str {
        &self.inner.workspace
    }

    pub fn models(&self) -> Vec<ModelInfo> {
        let mut models = self.inner.bridge.models();
        models.retain(|m| self.allowed(&m.key()));
        models
    }

    fn allowed(&self, key: &str) -> bool {
        self.inner
            .allowed
            .as_ref()
            .is_none_or(|allowed| allowed.iter().any(|m| m == key))
    }

    pub fn default_model(&self) -> &str {
        &self.inner.default_model
    }

    pub fn pins(&self) -> HashMap<String, Pin> {
        self.inner.pins.lock().unwrap().all()
    }

    pub async fn endpoints(&self, model: &str) -> Result<Vec<EndpointRow>, String> {
        self.inner.bridge.endpoints(model).await
    }

    pub fn pin(&self, model: String, pin: Pin) -> Result<(), String> {
        self.inner.pins.lock().unwrap().set(model, pin)
    }

    /// Recompute a pin's estimated cost when it is a day old. Best effort:
    /// failures leave the last known cost in place.
    pub async fn refresh_pin(&self, model: &str) -> Option<CostChange> {
        let (tag, previous) = {
            let pins = self.inner.pins.lock().unwrap();
            let pin = pins.get(model)?;
            if pin
                .cost_at
                .is_some_and(|at| now_ms().saturating_sub(at) < COST_REFRESH_MS)
            {
                return None;
            }
            (pin.tag.clone(), pin.cost)
        };

        let rows = self.inner.bridge.endpoints(model).await.ok()?;
        let row = rows.iter().find(|row| row.tag == tag)?;

        let mut pins = self.inner.pins.lock().unwrap();
        let current = pins.get(model)?;
        if current.tag != tag {
            return None;
        }
        let pin = Pin {
            tag,
            provider: row.provider.clone(),
            quant: row.quant.clone(),
            cost: Some(row.cost()),
            cost_at: Some(now_ms()),
            pinned_at: current.pinned_at,
        };
        pins.set(model.to_string(), pin.clone()).ok()?;
        Some(CostChange {
            model: model.to_string(),
            pin,
            previous,
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.inner.events.subscribe()
    }

    pub fn active_generations(&self) -> Vec<Generation> {
        self.inner
            .gens
            .lock()
            .unwrap()
            .values()
            .map(|g| g.info.clone())
            .collect()
    }

    pub fn queues(&self) -> HashMap<String, Vec<Queued>> {
        self.inner
            .gens
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, r)| !r.queue.is_empty())
            .map(|(id, r)| (id.clone(), r.queue.iter().cloned().collect()))
            .collect()
    }

    pub fn running(&self) -> usize {
        let waiting = self.inner.goals.lock().unwrap().waiting() as usize;
        self.inner.gens.lock().unwrap().len() + waiting
    }

    pub async fn generation_finished(&self) {
        self.inner.finished.notified().await
    }

    pub async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Store) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        let readers = self.inner.readers.clone();
        tokio::task::spawn_blocking(move || readers.with(f))
            .await
            .map_err(|e| format!("read task failed: {e}"))?
    }

    pub async fn attach(
        &self,
        conn: ConnId,
        session: Option<String>,
    ) -> Result<Vec<SandboxInfo>, String> {
        self.inner.sandboxes.attach(conn, session).await
    }

    pub fn session_of(&self, conn: ConnId) -> Option<String> {
        self.inner.sandboxes.session_of(conn)
    }

    pub async fn complete(
        &self,
        conn: ConnId,
        sandbox_id: &str,
        prefix: &str,
    ) -> Result<Vec<Completion>, String> {
        let (sandbox, _) = self.inner.sandboxes.get(conn, sandbox_id)?;
        Ok(complete::complete(sandbox.as_ref(), prefix).await)
    }

    pub fn disconnect(&self, conn: ConnId) {
        self.inner.sandboxes.detach(conn);
    }

    async fn insert_node(&self, node: Node, generation: Option<String>) -> Result<Node, String> {
        let gen_id = generation.clone();
        let node = self
            .inner
            .writer
            .run(move |s| {
                let mut node = node;
                if let Body::User(_) = node.body
                    && node.fork_kind.is_none()
                {
                    node.fork_kind = Some(s.fork_kind_for(node.parent_id.as_ref())?);
                }
                s.insert_node(&node, gen_id.as_deref())?;
                Ok((node.clone(), vec![Event::NodeCreated(node)]))
            })
            .await?;

        if let Some(generation) = generation
            && let Some(g) = self.inner.gens.lock().unwrap().get_mut(&generation)
        {
            g.info.leaf_node_id = node.id.clone();
        }

        Ok(node)
    }

    async fn update_node(&self, node: Node) -> Result<(), String> {
        self.inner
            .writer
            .run(move |s| {
                s.update_node(&node)?;
                Ok(((), vec![Event::NodeUpdated(node)]))
            })
            .await
    }

    async fn other_session(&self, parent: Option<NodeId>, sandbox_id: &str) -> Option<String> {
        let parent = parent?;
        let previous = self
            .read(move |s| match s.node(&parent)? {
                Some(node) => s.generation_for_user(&node.exchange_root_id),
                None => Ok(None),
            })
            .await
            .ok()??;
        (previous.sandbox_id != sandbox_id).then(|| OTHER_SESSION.to_string())
    }

    pub async fn submit(
        &self,
        conn: ConnId,
        parent: Option<NodeId>,
        text: String,
        params: LaunchParams,
        reset: bool,
    ) -> Result<Submitted, String> {
        let launch = self.launch(conn, &params)?;
        let notice = if launch.mode == SandboxMode::Session {
            self.other_session(parent.clone(), &launch.sandbox_id).await
        } else {
            None
        };
        self.cancel_goal_for_parent(parent.as_ref());
        let (user, generation, cancel) = self
            .start_generation(parent, text, None, &launch, VecDeque::new(), reset, false)
            .await?;
        tokio::spawn(
            self.clone()
                .run_generation(generation.clone(), user.clone(), launch, cancel),
        );

        Ok(Submitted {
            user,
            generation,
            notice,
        })
    }

    fn launch(&self, conn: ConnId, params: &LaunchParams) -> Result<Launch, String> {
        let main = self.resolve_model(&params.model, &params.thinking, params.daybreak, "")?;
        let subagent = match params.subagent_model.key() {
            Some(key) if self.inner.agent.tools.task => {
                self.resolve_model(key, &params.thinking, params.daybreak, " (subagent model)")?
            }
            _ => ModelLaunch {
                model: main.model.clone(),
                thinking: main.thinking.clone(),
                pin: main.pin.clone(),
                daybreak: main.daybreak,
            },
        };
        let (sandbox, mode) = self.inner.sandboxes.get(conn, &params.sandbox)?;
        Ok(Launch {
            sandbox,
            sandbox_id: params.sandbox.clone(),
            mode,
            main,
            subagent,
        })
    }

    fn resolve_model(
        &self,
        key: &str,
        thinking: &str,
        daybreak: Option<Daybreak>,
        role: &str,
    ) -> Result<ModelLaunch, String> {
        if !self.allowed(key) {
            return Err(format!(
                "Model '{key}'{role} is not in this project's models-list"
            ));
        }
        let model = self.inner.bridge.model(key)?;
        let thinking = model.clamp_thinking(thinking);
        let daybreak = daybreak.filter(|_| model.supports_daybreak());
        let key = model.key();
        let pin = self.inner.pins.lock().unwrap().get(&key).map(|p| p.tag.clone());
        if routable(&model) && pin.is_none() {
            return Err(format!(
                "No OpenRouter provider pinned for {key}{role}. Run /or-model to pin one."
            ));
        }
        Ok(ModelLaunch {
            model,
            thinking,
            pin,
            daybreak,
        })
    }

    async fn start_generation(
        &self,
        parent: Option<NodeId>,
        text: String,
        fork_kind: Option<ForkKind>,
        launch: &Launch,
        queue: VecDeque<Queued>,
        reset: bool,
        goal: bool,
    ) -> Result<(Node, Generation, CancellationToken), String> {
        let bash = UserBash::parse(&text);
        let status = if bash.is_some() {
            NodeStatus::RunningTools
        } else {
            NodeStatus::Complete
        };
        let generation_model = if bash.is_some() {
            bash::NAME.to_string()
        } else {
            launch.main.model.key()
        };

        let id = new_id();
        let user = self
            .insert_node(
                Node {
                    id: id.clone(),
                    parent_id: parent,
                    body: Body::User(UserPayload { text, bash, reset }),
                    status,
                    stop_reason: None,
                    exchange_root_id: id.clone(),
                    fork_kind,
                    created_at: now_ms(),
                    spawned_by: None,
                },
                None,
            )
            .await?;

        let generation = Generation {
            id: new_id(),
            root_user_id: id.clone(),
            leaf_node_id: id,
            state: GenerationState::Running,
            model: generation_model,
            sandbox_id: launch.sandbox_id.clone(),
            sandbox_mode: launch.mode,
            started_at: now_ms(),
            finished_at: None,
            error: None,
        };

        let cancel = CancellationToken::new();
        let queued: Vec<Queued> = queue.iter().cloned().collect();
        self.inner.gens.lock().unwrap().insert(
            generation.id.clone(),
            Running {
                info: generation.clone(),
                cancel: cancel.clone(),
                queue,
                accepting: true,
                goal,
            },
        );
        let started = generation.clone();
        let result = self
            .inner
            .writer
            .run(move |s| {
                s.insert_generation(&started)?;
                Ok(((), vec![Event::GenerationStarted(started)]))
            })
            .await;
        if let Err(e) = result {
            self.inner.gens.lock().unwrap().remove(&generation.id);
            self.inner.finished.notify_one();
            return Err(e);
        }
        if !queued.is_empty() {
            let _ = self.inner.events.send(Event::QueueChanged {
                generation: generation.id.clone(),
                queue: queued,
            });
        }

        Ok((user, generation, cancel))
    }

    pub fn abort(&self, generation: &str) -> Result<Vec<Queued>, String> {
        self.cancel_goal_for_generation(generation);
        let mut gens = self.inner.gens.lock().unwrap();
        let Some(running) = gens.get_mut(generation) else {
            return Err("Generation is not running".to_string());
        };
        running.cancel.cancel();
        running.accepting = false;
        Ok(self.drain_queue(generation, running))
    }

    pub fn queue(&self, generation: &str, kind: QueueKind, text: String) -> Result<(), String> {
        if text.trim().is_empty() {
            return Err("Cannot queue an empty message".to_string());
        }
        if UserBash::parse(&text).is_some() {
            return Err("Shell commands cannot be queued".to_string());
        }
        if !self.inner.gens.lock().unwrap().get(generation).is_some_and(|r| r.accepting) {
            return Err("Generation is not running".to_string());
        }
        self.cancel_goal_for_generation(generation);
        let mut gens = self.inner.gens.lock().unwrap();
        let Some(running) = gens.get_mut(generation).filter(|r| r.accepting) else {
            return Err("Generation is not running".to_string());
        };
        running.queue.push_back(Queued { kind, text });
        let _ = self.inner.events.send(Event::QueueChanged {
            generation: generation.to_string(),
            queue: running.queue.iter().cloned().collect(),
        });
        Ok(())
    }

    pub fn dequeue(&self, generation: &str) -> Result<Vec<Queued>, String> {
        let mut gens = self.inner.gens.lock().unwrap();
        let Some(running) = gens.get_mut(generation) else {
            return Err("Generation is not running".to_string());
        };
        Ok(self.drain_queue(generation, running))
    }

    fn drain_queue(&self, generation: &str, running: &mut Running) -> Vec<Queued> {
        let queue = running.take_queue();
        if !queue.is_empty() {
            let _ = self.inner.events.send(Event::QueueChanged {
                generation: generation.to_string(),
                queue: vec![],
            });
        }
        queue
    }

    fn steer_pending(&self, generation: &str) -> bool {
        self.inner
            .gens
            .lock()
            .unwrap()
            .get(generation)
            .is_some_and(|r| r.queue.iter().any(|q| q.kind == QueueKind::Steer))
    }

    fn take_next(&self, generation: &str, outcome: &Outcome) -> Option<(Queued, VecDeque<Queued>)> {
        let mut gens = self.inner.gens.lock().unwrap();
        let running = gens.get_mut(generation)?;
        running.accepting = false;
        let mut queue = std::mem::take(&mut running.queue);
        if !matches!(outcome, Outcome::Done | Outcome::Steered) {
            return None;
        }
        let pos = queue
            .iter()
            .position(|q| q.kind == QueueKind::Steer)
            .unwrap_or(0);
        let next = queue.remove(pos)?;
        Some((next, queue))
    }

    async fn run_bash(
        &self,
        mut user: Node,
        sandbox: &dyn Sandbox,
        cancel: &CancellationToken,
    ) -> Outcome {
        let Some(command) = user.user_bash().map(|b| b.command.clone()) else {
            return Outcome::Error("Not a bash command".to_string());
        };
        let (result, end) = bash::run_user(sandbox, &command, cancel).await;
        let (status, outcome) = match end {
            ToolEnd::Done => (NodeStatus::Complete, Outcome::Done),
            ToolEnd::Aborted => (NodeStatus::Aborted, Outcome::Aborted),
            ToolEnd::SandboxGone => (
                NodeStatus::Error,
                Outcome::Error(SANDBOX_GONE.to_string()),
            ),
        };
        user.status = status;
        if let Some(bash) = user.user_bash_mut() {
            bash.result = Some(result);
        }
        match self.update_node(user).await {
            Ok(()) => outcome,
            Err(e) => Outcome::Error(e),
        }
    }

    async fn run_generation(
        self,
        mut generation: Generation,
        mut user: Node,
        mut launch: Launch,
        mut cancel: CancellationToken,
    ) {
        loop {
            let goal = self
                .inner
                .gens
                .lock()
                .unwrap()
                .get(&generation.id)
                .is_some_and(|r| r.goal);
            let outcome = if user.user_bash().is_some() {
                self.run_bash(user, launch.sandbox.as_ref(), &cancel).await
            } else {
                let store = LocalStore {
                    rt: self.clone(),
                    generation: Some(generation.id.clone()),
                    leaf: Mutex::new(generation.leaf_node_id.clone()),
                };
                let id = generation.id.clone();
                let steer_pending = || self.steer_pending(&id);
                let window = launch.main.model.context_window;
                let turn_end = |node: &Node| self.goal_turn_end(&id, node, window);
                let goal_complete = || self.goal_complete(&id);
                let spawner = SubagentSpawner {
                    rt: &self,
                    launch: &launch,
                };
                let main = &launch.main;
                let outcome = self
                    .inner
                    .agent
                    .run(
                        RunContext {
                            store: &store,
                            sandbox: &*launch.sandbox,
                            bridge: &self.inner.bridge,
                            model: &main.model,
                            thinking: &main.thinking,
                            system_prompt: &self.inner.system_prompt,
                            pin: main.pin.as_deref(),
                            daybreak: main.daybreak,
                            cancel: &cancel,
                            steer_pending: &steer_pending,
                            turn_end: &turn_end,
                            goal,
                            goal_complete: &goal_complete,
                            spawner: self.inner.agent.tools.task.then_some(&spawner as &dyn Spawner),
                        },
                        &generation.root_user_id,
                    )
                    .await;
                generation.leaf_node_id = store.leaf.into_inner().unwrap();
                outcome
            };
            let next = self.take_next(&generation.id, &outcome);

            generation.finished_at = Some(now_ms());
            match &outcome {
                Outcome::Done | Outcome::Steered => {
                    generation.state = GenerationState::Done
                }
                Outcome::Aborted => generation.state = GenerationState::Aborted,
                Outcome::TurnLimit => {
                    generation.state = GenerationState::Error;
                    generation.error = Some(format!(
                        "Turn limit of {} reached",
                        self.inner.agent.max_turns
                    ));
                }
                Outcome::Error(e) => {
                    generation.state = GenerationState::Error;
                    generation.error = Some(e.clone());
                }
            }

            let mut chained = None;
            let mut retry = None;
            if let Some((queued, rest)) = next {
                let parent = Some(generation.leaf_node_id.clone());
                let goal = goal && self.goal_owns(&generation.id);
                match self
                    .start_generation(parent, queued.text, Some(ForkKind::Tail), &launch, rest, false, goal)
                    .await
                {
                    Ok(started) => {
                        self.goal_follow(&generation.id, &started.1.id);
                        chained = Some((started, None));
                    }
                    Err(e) => {
                        generation.state = GenerationState::Error;
                        generation.error = Some(format!("Failed to send queued message: {e}"));
                        self.cancel_goal_for_generation(&generation.id);
                    }
                }
            } else {
                match self.goal_next(&generation, &outcome, launch.mode) {
                    Next::Stop => {}
                    Next::Lap => {
                        if let Some(s) = self.goal_begin(generation.leaf_node_id.clone(), None).await {
                            chained = Some(((s.user, s.generation, s.cancel), Some(s.launch)));
                        }
                    }
                    Next::Retry { error, sandbox } => retry = Some((error, sandbox)),
                }
            }

            match chained {
                Some(((next_user, next_generation, next_cancel), next_launch)) => {
                    self.finish_generation(generation).await;
                    user = next_user;
                    generation = next_generation;
                    cancel = next_cancel;
                    if let Some(next_launch) = next_launch {
                        launch = next_launch;
                    }
                }
                None => {
                    let leaf = generation.leaf_node_id.clone();
                    drop(launch);
                    self.finish_generation(generation).await;
                    let Some((error, sandbox)) = retry else {
                        return;
                    };
                    if !self.goal_wait(sandbox).await {
                        return;
                    }
                    let Some(s) = self.goal_begin(leaf, Some(error)).await else {
                        return;
                    };
                    user = s.user;
                    generation = s.generation;
                    cancel = s.cancel;
                    launch = s.launch;
                }
            }
        }
    }

    async fn finish_generation(&self, generation: Generation) {
        self.inner.gens.lock().unwrap().remove(&generation.id);
        let id = generation.id.clone();
        let result = self
            .inner
            .writer
            .run(move |s| {
                s.update_generation(&generation)?;
                Ok(((), vec![Event::GenerationFinished(generation)]))
            })
            .await;
        if let Err(e) = result {
            eprintln!("failed to finish generation {id}: {e}");
        }
        self.inner.finished.notify_one();
    }
}

struct LocalStore {
    rt: Runtime,
    generation: Option<String>,
    leaf: Mutex<NodeId>,
}

#[async_trait]
impl TurnStore for LocalStore {
    async fn path(&self, leaf: &str) -> Result<Vec<Node>, String> {
        let leaf = leaf.to_string();
        self.rt.read(move |s| s.context_path(&leaf)).await
    }

    async fn insert_turn(&self, node: &Node) -> Result<(), String> {
        self.rt
            .insert_node(node.clone(), self.generation.clone())
            .await?;
        *self.leaf.lock().unwrap() = node.id.clone();
        Ok(())
    }

    async fn update_turn(&self, node: &Node) -> Result<(), String> {
        self.rt.update_node(node.clone()).await
    }

    fn publish_turn(&self, node: &Node) {
        let _ = self.rt.inner.events.send(Event::NodeUpdated(node.clone()));
    }
}
