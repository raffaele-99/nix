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
    sync::{Arc, Mutex, MutexGuard},
};

use async_trait::async_trait;
use goal::{Goal, Next};
use rai_agent::{
    Agent, Host, ModelLaunch, Outcome, RunContext, ToolEnd, Tools, TurnEnd, bash, task::Spawner,
};
use rai_ai::{Bridge, Daybreak, EndpointRow, ModelInfo, Pin, Thinking, UsageInfo, routable};
use rai_protocol::{
    Completion, CostChange, Event, LaunchParams, QueueKind, Queued, SandboxInfo, Submitted,
};
use rai_sandbox::Sandbox;
use rai_tree::{
    Body, ForkKind, Generation, GenerationState, Node, NodeId, NodeStatus, SandboxMode, Store,
    UserBash, UserPayload, new_id, now_ms,
};
use tokio::sync::{Notify, Semaphore, broadcast};
use tokio_util::sync::CancellationToken;

use pins::Pins;
use sandboxes::SandboxPool;
pub use server::serve;
use subagent::SubagentSpawner;
use writer::{ReadPool, Writer};

const EVENT_CAPACITY: usize = 1024;
const COST_REFRESH_MS: i64 = 24 * 60 * 60 * 1000;
const MAX_TURNS: usize = 200;
const SUBAGENT_MAX_TURNS: usize = 50;
const SUBAGENT_SLOTS: usize = 4;
const NOT_RUNNING: &str = "Generation is not running";
const OTHER_SESSION: &str =
    "Earlier turns ran in another session sandbox; their files are not available here";

pub type ConnId = u64;

pub struct RuntimeConfig {
    pub db_path: PathBuf,
    pub sandbox_dir: PathBuf,
    pub pins_path: PathBuf,
    pub workspace: String,
    pub system_prompt: String,
    pub subagent_system_prompt: String,
    pub tools: Tools,
    pub default_model: String,
    pub allowed: Option<Vec<String>>,
}

struct Running {
    info: Generation,
    cancel: CancellationToken,
    queue: VecDeque<Queued>,
    accepting: bool,
}

#[derive(Default)]
struct State {
    gens: HashMap<String, Running>,
    goal: Option<Goal>,
    last_goal: Option<String>,
    goal_locked: bool,
}

impl State {
    fn owns_goal(&self, generation: &str) -> bool {
        self.goal
            .as_ref()
            .is_some_and(|g| g.generation.as_deref() == Some(generation))
    }
}

struct Launch {
    sandbox: Arc<dyn Sandbox>,
    sandbox_id: String,
    mode: SandboxMode,
    main: ModelLaunch,
    subagent: ModelLaunch,
    subagents: bool,
}

struct NewGen {
    parent: Option<NodeId>,
    text: String,
    fork_kind: Option<ForkKind>,
    queue: VecDeque<Queued>,
    reset: bool,
}

impl NewGen {
    fn new(parent: Option<NodeId>, text: String) -> NewGen {
        NewGen {
            parent,
            text,
            fork_kind: None,
            queue: VecDeque::new(),
            reset: false,
        }
    }
}

struct Started {
    user: Node,
    generation: Generation,
    cancel: CancellationToken,
}

impl Started {
    fn submitted(&self, notice: Option<String>) -> Submitted {
        Submitted {
            user: self.user.clone(),
            generation: self.generation.clone(),
            notice,
        }
    }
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
    state: Mutex<State>,
    sandboxes: Arc<SandboxPool>,
    pins: Mutex<Pins>,
    finished: Notify,
}

#[derive(Clone)]
pub struct Runtime {
    inner: Arc<Inner>,
}

impl Runtime {
    pub fn start(config: RuntimeConfig, bridge: Bridge) -> Result<Runtime, String> {
        let RuntimeConfig {
            db_path,
            sandbox_dir,
            pins_path,
            workspace,
            system_prompt,
            subagent_system_prompt,
            tools,
            default_model,
            allowed,
        } = config;
        let store = Store::open(&db_path)?;
        let recovered = store.recover()?;
        if !recovered.is_empty() {
            eprintln!("recovered {} interrupted node(s)", recovered.len());
        }

        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        let writer = Writer::spawn(store, events.clone());
        let sandboxes = SandboxPool::new(sandbox_dir, events.clone(), tools.bash);
        tokio::spawn(sandboxes.clone().run());

        let runtime = Runtime {
            inner: Arc::new(Inner {
                workspace,
                system_prompt,
                subagent_system_prompt,
                subagent: Agent {
                    max_turns: SUBAGENT_MAX_TURNS,
                    tools: Tools {
                        task: false,
                        ..tools.clone()
                    },
                },
                forked: Agent {
                    max_turns: SUBAGENT_MAX_TURNS,
                    tools: tools.clone(),
                },
                agent: Agent {
                    max_turns: MAX_TURNS,
                    tools,
                },
                subagent_slots: Arc::new(Semaphore::new(SUBAGENT_SLOTS)),
                bridge,
                default_model,
                allowed,
                writer,
                readers: Arc::new(ReadPool::new(db_path)),
                events,
                state: Mutex::default(),
                sandboxes,
                pins: Mutex::new(Pins::load(pins_path)),
                finished: Notify::new(),
            }),
        };
        tokio::spawn(watch_models(Arc::downgrade(&runtime.inner)));
        Ok(runtime)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.inner.state.lock().unwrap()
    }

    pub fn workspace(&self) -> &str {
        &self.inner.workspace
    }

    pub fn subagents_enabled(&self) -> bool {
        self.inner.agent.tools.task
    }

    fn notify_models(&self, previous: &mut Vec<ModelInfo>) {
        let models = self.models();
        if models == *previous {
            return;
        }
        if !models.iter().any(|m| m.key() == self.inner.default_model) {
            eprintln!(
                "default model '{}' is no longer available after model refresh",
                self.inner.default_model
            );
        }
        *previous = models.clone();
        let _ = self.inner.events.send(Event::ModelsChanged { models });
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

    pub async fn usage(&self, model: &str) -> Option<UsageInfo> {
        self.inner.bridge.usage(model).await.ok().flatten()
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
        self.state().gens.values().map(|g| g.info.clone()).collect()
    }

    pub fn queues(&self) -> HashMap<String, Vec<Queued>> {
        self.state()
            .gens
            .iter()
            .filter(|(_, r)| !r.queue.is_empty())
            .map(|(id, r)| (id.clone(), r.queue.iter().cloned().collect()))
            .collect()
    }

    pub fn running(&self) -> usize {
        let state = self.state();
        let waiting = state.goal.as_ref().is_some_and(|g| g.generation.is_none());
        state.gens.len() + waiting as usize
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

    pub fn attach(
        &self,
        conn: ConnId,
        session: Option<String>,
    ) -> Result<Vec<SandboxInfo>, String> {
        self.inner.sandboxes.attach(conn, session)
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
            && let Some(g) = self.state().gens.get_mut(&generation)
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
        let notice = match launch.mode {
            SandboxMode::Session => self.other_session(parent.clone(), &launch.sandbox_id).await,
            _ => None,
        };
        self.cancel_goal_for_parent(parent.as_ref());
        let request = NewGen {
            reset,
            ..NewGen::new(parent, text)
        };
        let started = self.start_generation(request, &launch).await?;
        let submitted = started.submitted(notice);
        self.spawn_generation(started, launch);
        Ok(submitted)
    }

    fn spawn_generation(&self, started: Started, launch: Launch) {
        tokio::spawn(self.clone().run_generation(started, launch));
    }

    fn launch(&self, conn: ConnId, params: &LaunchParams) -> Result<Launch, String> {
        let main = self.resolve_model(&params.model, params.thinking, params.daybreak, "")?;
        let subagents = self.inner.agent.tools.task && params.subagents;
        let subagent = match params.subagent_model.key() {
            Some(key) if subagents => {
                self.resolve_model(key, params.thinking, params.daybreak, " (subagent model)")?
            }
            _ => main.clone(),
        };
        let (sandbox, mode) = self.inner.sandboxes.get(conn, &params.sandbox)?;
        Ok(Launch {
            sandbox,
            sandbox_id: params.sandbox.clone(),
            mode,
            main,
            subagent,
            subagents,
        })
    }

    fn resolve_model(
        &self,
        key: &str,
        thinking: Thinking,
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
        let routed = routable(&model);
        let pin = routed
            .then(|| {
                self.inner
                    .pins
                    .lock()
                    .unwrap()
                    .get(&key)
                    .map(|p| p.tag.clone())
            })
            .flatten();
        if routed && pin.is_none() {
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

    async fn start_generation(&self, request: NewGen, launch: &Launch) -> Result<Started, String> {
        let NewGen {
            parent,
            text,
            fork_kind,
            queue,
            reset,
        } = request;
        let bash = UserBash::parse(&text);
        let (status, generation_model) = match bash {
            Some(_) => (NodeStatus::RunningTools, bash::NAME.to_string()),
            None => (NodeStatus::Complete, launch.main.model.key()),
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
        {
            let mut state = self.state();
            let running = state
                .gens
                .entry(generation.id.clone())
                .insert_entry(Running {
                    info: generation.clone(),
                    cancel: cancel.clone(),
                    queue,
                    accepting: true,
                });
            if !running.get().queue.is_empty() {
                self.publish_queue(&generation.id, running.get());
            }
        }
        let inserted = generation.clone();
        let result = self
            .inner
            .writer
            .run(move |s| {
                s.insert_generation(&inserted)?;
                Ok(((), vec![Event::GenerationStarted(inserted)]))
            })
            .await;
        if let Err(e) = result {
            self.state().gens.remove(&generation.id);
            self.inner.finished.notify_one();
            return Err(e);
        }

        Ok(Started {
            user,
            generation,
            cancel,
        })
    }

    fn publish_queue(&self, generation: &str, running: &Running) {
        let _ = self.inner.events.send(Event::QueueChanged {
            generation: generation.to_string(),
            queue: running.queue.iter().cloned().collect(),
        });
    }

    pub fn abort(&self, generation: &str) -> Result<Vec<Queued>, String> {
        let mut state = self.state();
        self.cancel_goal_locked(&mut state, generation);
        let running = state.gens.get_mut(generation).ok_or(NOT_RUNNING)?;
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
        let mut state = self.state();
        if !state.gens.get(generation).is_some_and(|r| r.accepting) {
            return Err(NOT_RUNNING.to_string());
        }
        self.cancel_goal_locked(&mut state, generation);
        let running = state.gens.get_mut(generation).ok_or(NOT_RUNNING)?;
        running.queue.push_back(Queued { kind, text });
        self.publish_queue(generation, running);
        Ok(())
    }

    pub fn dequeue(&self, generation: &str) -> Result<Vec<Queued>, String> {
        let mut state = self.state();
        let running = state.gens.get_mut(generation).ok_or(NOT_RUNNING)?;
        Ok(self.drain_queue(generation, running))
    }

    fn drain_queue(&self, generation: &str, running: &mut Running) -> Vec<Queued> {
        let queue: Vec<Queued> = running.queue.drain(..).collect();
        if !queue.is_empty() {
            self.publish_queue(generation, running);
        }
        queue
    }

    fn steer_pending(&self, generation: &str) -> bool {
        self.state()
            .gens
            .get(generation)
            .is_some_and(|r| r.queue.iter().any(|q| q.kind == QueueKind::Steer))
    }

    fn take_next(&self, generation: &str, outcome: &Outcome) -> Option<(Queued, VecDeque<Queued>)> {
        let mut state = self.state();
        let running = state.gens.get_mut(generation)?;
        running.accepting = false;
        let mut queue = std::mem::take(&mut running.queue);
        if *outcome != Outcome::Done {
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
        let (result, end) = bash::exec(sandbox, &command, None, cancel).await;
        let (status, outcome) = match end {
            ToolEnd::Done => (NodeStatus::Complete, Outcome::Done),
            ToolEnd::Aborted => (NodeStatus::Aborted, Outcome::Aborted),
            ToolEnd::SandboxGone => (NodeStatus::Error, Outcome::SandboxGone),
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

    async fn run_once(&self, started: Started, launch: &Launch) -> (Generation, Outcome) {
        let Started {
            user,
            mut generation,
            cancel,
        } = started;
        if user.user_bash().is_some() {
            let outcome = self.run_bash(user, launch.sandbox.as_ref(), &cancel).await;
            return (generation, outcome);
        }
        let host = LocalStore {
            rt: self,
            generation: Some(&generation.id),
            window: launch.main.model.context_window,
            spawner: launch
                .subagents
                .then_some(SubagentSpawner { rt: self, launch }),
        };
        let ctx = RunContext {
            host: &host,
            sandbox: &*launch.sandbox,
            bridge: &self.inner.bridge,
            model: &launch.main,
            system_prompt: &self.inner.system_prompt,
            cancel: &cancel,
        };
        let end = self.inner.agent.run(ctx, &generation.root_user_id).await;
        generation.leaf_node_id = end.leaf;
        (generation, end.outcome)
    }

    async fn run_generation(self, mut started: Started, mut launch: Launch) {
        loop {
            let (generation, outcome) = self.run_once(started, &launch).await;
            match self.advance(generation, outcome, launch).await {
                Some((next, next_launch)) => {
                    started = next;
                    launch = next_launch;
                }
                None => return,
            }
        }
    }

    async fn advance(
        &self,
        mut generation: Generation,
        outcome: Outcome,
        launch: Launch,
    ) -> Option<(Started, Launch)> {
        let next = self.take_next(&generation.id, &outcome);
        generation.finished_at = Some(now_ms());
        (generation.state, generation.error) = match &outcome {
            Outcome::Done => (GenerationState::Done, None),
            Outcome::Aborted => (GenerationState::Aborted, None),
            other => (GenerationState::Error, other.error()),
        };
        let leaf = generation.leaf_node_id.clone();

        if let Some((queued, queue)) = next {
            let request = NewGen {
                fork_kind: Some(ForkKind::Tail),
                queue,
                ..NewGen::new(Some(leaf), queued.text)
            };
            let chained = match self.start_generation(request, &launch).await {
                Ok(started) => {
                    self.goal_follow(&generation.id, &started.generation.id);
                    Some((started, launch))
                }
                Err(e) => {
                    generation.state = GenerationState::Error;
                    generation.error = Some(format!("Failed to send queued message: {e}"));
                    self.cancel_goal_for_generation(&generation.id);
                    None
                }
            };
            self.finish_generation(generation).await;
            return chained;
        }

        match self.goal_next(&generation, &outcome, launch.mode) {
            Next::Stop => {
                self.finish_generation(generation).await;
                None
            }
            Next::Lap => {
                let next = self.goal_begin(leaf, None).await;
                self.finish_generation(generation).await;
                next
            }
            Next::Retry { error, sandbox } => {
                drop(launch);
                self.finish_generation(generation).await;
                if !self.goal_wait(sandbox).await {
                    return None;
                }
                self.goal_begin(leaf, Some(error)).await
            }
        }
    }

    async fn finish_generation(&self, generation: Generation) {
        self.state().gens.remove(&generation.id);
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

struct LocalStore<'a> {
    rt: &'a Runtime,
    generation: Option<&'a str>,
    window: u64,
    spawner: Option<SubagentSpawner<'a>>,
}

#[async_trait]
impl Host for LocalStore<'_> {
    async fn path(&self, leaf: &str) -> Result<Vec<Node>, String> {
        let leaf = leaf.to_string();
        self.rt.read(move |s| s.context_path(&leaf)).await
    }

    async fn insert_turn(&self, node: &Node) -> Result<(), String> {
        let generation = self.generation.map(str::to_string);
        self.rt.insert_node(node.clone(), generation).await?;
        Ok(())
    }

    async fn update_turn(&self, node: &Node) -> Result<(), String> {
        self.rt.update_node(node.clone()).await
    }

    fn publish_turn(&self, node: &Node) {
        let _ = self.rt.inner.events.send(Event::NodeUpdated(node.clone()));
    }

    fn steer_pending(&self) -> bool {
        self.generation.is_some_and(|g| self.rt.steer_pending(g))
    }

    fn turn_end(&self, node: &Node) -> TurnEnd {
        match self.generation {
            Some(g) => self.rt.goal_turn_end(g, node, self.window),
            None => TurnEnd::Continue,
        }
    }

    fn goal_active(&self) -> bool {
        self.generation
            .is_some_and(|g| self.rt.state().owns_goal(g))
    }

    fn goal_complete(&self) -> Result<(), &'static str> {
        match self.generation {
            Some(g) => self.rt.goal_complete(g),
            None => Err("No active goal for this generation."),
        }
    }

    fn spawner(&self) -> Option<&dyn Spawner> {
        self.spawner.as_ref().map(|s| s as &dyn Spawner)
    }
}
async fn watch_models(inner: std::sync::Weak<Inner>) {
    let (mut models, mut previous) = {
        let Some(inner) = inner.upgrade() else {
            return;
        };
        let runtime = Runtime { inner };
        (runtime.inner.bridge.subscribe_models(), runtime.models())
    };
    models.mark_unchanged();
    while models.changed().await.is_ok() {
        let Some(inner) = inner.upgrade() else {
            return;
        };
        Runtime { inner }.notify_models(&mut previous);
    }
}
