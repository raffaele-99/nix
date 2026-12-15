mod cache;
mod input;
mod models;
mod nav;
mod prompt;
mod runs;

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use rai_protocol::client::{Connection, Incoming};
use rai_protocol::{
    Daybreak, Event, Generation, GenerationState, GoalInfo, Hello, ModelInfo, Node, NodeId,
    NodeKind, NodeStatus, NodeSummary, Pin, QueueKind, Queued, Request, Response, SandboxInfo,
    SandboxMode, SubagentModel, Submitted, Thinking, ToolState, UsageInfo,
};

pub use cache::{Cache, CacheKey};
pub use models::{EndpointPicker, ModelPicker, ModelTarget, SubagentPicker};
pub use prompt::PathMenu;

use crate::{
    complete::Word,
    conversation::{Conversation, TaskKey, Tasks, fork_context_len, running_tool},
    editor::{Editor, ViMode},
    graph::{GraphSel, Slot},
    keymap::Keymap,
};

const USAGE_POLL: Duration = Duration::from_secs(120);
const USAGE_RETRY: Duration = Duration::from_secs(30);

pub struct Startup {
    pub session: Option<String>,
    pub mode: SandboxMode,
    pub model: String,
    pub daybreak: Option<Daybreak>,
    pub subagent_model: SubagentModel,
    pub default_goal: Option<String>,
    pub goal_limit: Option<f64>,
}

#[derive(Clone)]
struct Snap {
    text: Vec<char>,
    cursor: usize,
}

impl Snap {
    fn of(editor: &Editor) -> Snap {
        Snap {
            text: editor.chars().to_vec(),
            cursor: editor.cursor(),
        }
    }

    fn fresh(&self, editor: &Editor) -> bool {
        editor.cursor() == self.cursor && editor.chars() == self.text.as_slice()
    }
}

enum Pending {
    Cache(CacheKey, u64),
    Path(NodeId),
    Search,
    EditResend,
    Attach,
    Restore,
    Queue(String),
    Submit { text: String, reset: bool },
    Endpoints,
    Usage,
    Pin,
    RefreshPin,
    Subagents,
    Goal,
    GoalStart,
    Complete { word: Word, snap: Snap },
}

pub enum Screen {
    Prompt,
    Graph,
    Search,
    Models(ModelPicker),
    Endpoints(EndpointPicker),
    SubagentStatus(SubagentPicker),
}

struct Net {
    conn: Arc<Connection>,
    pending: HashMap<u64, Pending>,
}

pub struct Server {
    pub workspace: String,
    pub models: Vec<ModelInfo>,
    pub pins: HashMap<String, Pin>,
    pub gens: HashMap<String, Generation>,
    pub queues: HashMap<String, Vec<Queued>>,
    pub sandboxes: Vec<SandboxInfo>,
    pub goal: Option<GoalInfo>,
    pub subagents: bool,
    finished_leaf: HashMap<String, NodeId>,
}

pub struct Settings {
    pub model: String,
    pub thinking: Thinking,
    pub daybreak: Option<Daybreak>,
    last_daybreak: Daybreak,
    pub subagent_model: SubagentModel,
    pub subagents: bool,
    pub sandbox: Option<String>,
    default_mode: SandboxMode,
    pub goal_limit: Option<f64>,
    default_goal: Option<String>,
    session: Option<String>,
}

#[derive(Default)]
struct TpsTrack {
    root: NodeId,
    first: HashMap<NodeId, Instant>,
    done: HashSet<NodeId>,
    output: u64,
    ms: u64,
}

impl TpsTrack {
    fn new(root: NodeId) -> TpsTrack {
        TpsTrack {
            root,
            ..TpsTrack::default()
        }
    }

    fn observe(&mut self, node: &Node) -> Option<String> {
        let turn = node.turn()?;
        if node.exchange_root_id != self.root {
            return None;
        }
        if turn.message.has_content() {
            self.first.entry(node.id.clone()).or_insert_with(Instant::now);
        }
        if node.status == NodeStatus::Streaming || self.done.contains(&node.id) {
            return None;
        }
        let first = self.first.get(&node.id)?;
        let usage = turn.message.usage()?;
        let ms = first.elapsed().as_millis() as u64;
        if usage.output == 0 || ms == 0 {
            return None;
        }
        self.done.insert(node.id.clone());
        self.output += usage.output;
        self.ms += ms;
        let tps = usage.output as f64 / (ms as f64 / 1000.0);
        let avg = self.output as f64 / (self.ms as f64 / 1000.0);
        Some(format!("{tps:.1}tps ({avg:.1} avg)"))
    }
}

struct Back {
    cursor: Option<NodeId>,
    follow: bool,
    generation: Option<String>,
}

pub struct Chat {
    pub cursor: Option<NodeId>,
    pub follow: bool,
    pub conv: Conversation,
    pub expanded: bool,
    pub show_thinking: bool,
    pub tool_started: HashMap<String, Instant>,
    tps_track: Option<TpsTrack>,
    pub tps: Option<String>,
    back: Vec<Back>,
    pub clear_next: bool,
}

pub struct GraphView {
    pub sel: GraphSel,
    pub detailed: bool,
    pub descend: bool,
    pub off: (isize, isize),
    pub msg: Option<(String, bool)>,
    pub layout: Vec<Slot>,
    pub memory: HashMap<GraphSel, GraphSel>,
    pub search: String,
    pub hits: Vec<NodeSummary>,
    pub hit_idx: usize,
}

impl GraphView {
    fn reset(&mut self, sel: GraphSel) {
        self.detailed = false;
        self.sel = sel;
        self.off = (0, 0);
        self.msg = None;
        self.layout.clear();
        self.memory.clear();
    }
}

pub struct UsagePoll {
    pub info: Option<UsageInfo>,
    inflight: bool,
    due: Instant,
}

impl UsagePoll {
    fn due(&self) -> bool {
        !self.inflight && Instant::now() >= self.due
    }

    fn reset(&mut self) {
        self.info = None;
        self.due = Instant::now();
    }

    fn start(&mut self) {
        self.inflight = true;
        self.due = Instant::now() + USAGE_POLL;
    }

    fn fail(&mut self) {
        self.inflight = false;
        self.due = Instant::now() + USAGE_RETRY;
    }
}

#[derive(Default)]
struct Progress {
    last: Option<NodeSummary>,
    activity: String,
}

impl Progress {
    fn note(&mut self, summary: &NodeSummary) {
        let newer = self.last.as_ref().is_none_or(|last| {
            last.id == summary.id || (summary.created_at, &summary.id) >= (last.created_at, &last.id)
        });
        if newer {
            let activity = activity(summary);
            if !activity.is_empty() {
                self.activity = activity;
            }
            self.last = Some(summary.clone());
        }
    }

    fn label(&self) -> String {
        match self.last.as_ref().map(activity) {
            Some(current) if !current.is_empty() => current,
            _ if !self.activity.is_empty() => self.activity.clone(),
            _ if self.last.as_ref().is_some_and(|s| s.kind == NodeKind::Turn) => {
                "thinking".to_string()
            }
            _ => String::new(),
        }
    }
}

fn activity(summary: &NodeSummary) -> String {
    if let Some(tool) = summary.tools.iter().rev().find(|t| t.state == ToolState::Pending) {
        tool.label.clone()
    } else if summary.kind == NodeKind::Turn {
        summary.reasoning.clone().unwrap_or_else(|| summary.label.clone())
    } else {
        String::new()
    }
}

#[derive(Default)]
struct Subagents {
    roots: HashMap<TaskKey, NodeId>,
    progress: HashMap<NodeId, Progress>,
}

#[derive(Default)]
struct Menus {
    command_sel: Option<(String, usize)>,
    path: Option<PathMenu>,
}

pub struct App {
    net: Net,
    pub cache: Cache,
    pub server: Server,
    pub settings: Settings,
    pub chat: Chat,
    pub graph: GraphView,
    pub usage: UsagePoll,
    subagents: Subagents,
    runs: runs::Runs,
    pub screen: Screen,
    pub editor: Editor,
    keymap: Keymap,
    menus: Menus,
    last_ctrl_c: Option<Instant>,
    pub quit: bool,
    pub yank: Option<String>,
}

impl App {
    pub fn new(conn: Arc<Connection>, startup: Startup) -> App {
        App {
            net: Net {
                conn,
                pending: HashMap::new(),
            },
            cache: Cache::default(),
            server: Server {
                workspace: String::new(),
                models: vec![],
                pins: HashMap::new(),
                gens: HashMap::new(),
                queues: HashMap::new(),
                sandboxes: vec![],
                goal: None,
                subagents: true,
                finished_leaf: HashMap::new(),
            },
            settings: Settings {
                model: startup.model,
                thinking: Thinking::default(),
                daybreak: startup.daybreak,
                last_daybreak: startup.daybreak.unwrap_or(Daybreak::Blue),
                subagent_model: startup.subagent_model,
                subagents: true,
                sandbox: None,
                default_mode: startup.mode,
                goal_limit: startup.goal_limit,
                default_goal: startup.default_goal,
                session: startup.session,
            },
            chat: Chat {
                cursor: None,
                follow: false,
                conv: Conversation::default(),
                expanded: false,
                show_thinking: true,
                tool_started: HashMap::new(),
                tps_track: None,
                tps: None,
                back: vec![],
                clear_next: false,
            },
            graph: GraphView {
                sel: GraphSel::Root,
                detailed: false,
                descend: false,
                off: (0, 0),
                msg: None,
                layout: vec![],
                memory: HashMap::new(),
                search: String::new(),
                hits: vec![],
                hit_idx: 0,
            },
            usage: UsagePoll {
                info: None,
                inflight: false,
                due: Instant::now(),
            },
            subagents: Subagents::default(),
            runs: runs::Runs::default(),
            screen: Screen::Prompt,
            editor: Editor::default(),
            keymap: Keymap::new(),
            menus: Menus::default(),
            last_ctrl_c: None,
            quit: false,
            yank: None,
        }
    }

    fn send(&mut self, request: Request, pending: Pending) {
        let id = self.net.conn.send(request);
        self.net.pending.insert(id, pending);
    }

    pub fn flush(&mut self) {
        for (key, epoch) in self.cache.take_misses() {
            self.send(key.request(), Pending::Cache(key, epoch));
        }
    }

    fn report(&mut self, msg: impl Into<String>, error: bool) {
        let msg = msg.into();
        if self.in_graph() {
            self.graph.msg = Some((msg.clone(), error));
        }
        if error || !self.in_graph() {
            self.chat.conv.notice(msg, error);
        }
    }

    fn info(&mut self, msg: impl Into<String>) {
        self.report(msg, false);
    }

    fn error(&mut self, msg: impl Into<String>) {
        self.report(msg, true);
    }

    pub fn in_graph(&self) -> bool {
        matches!(self.screen, Screen::Graph | Screen::Search)
    }

    pub fn vi_mode(&self) -> Option<ViMode> {
        matches!(self.screen, Screen::Prompt).then(|| self.editor.mode())
    }

    pub fn busy(&self) -> bool {
        self.viewed_generation().is_some()
            || self.chat.conv.nodes.last().is_some_and(|n| n.status.is_running())
    }

    fn viewed_generation(&self) -> Option<String> {
        let leaf = match self.chat.conv.spawned_by() {
            Some(spawn) => &spawn.turn_id,
            None => &self.chat.conv.nodes.last()?.id,
        };
        self.server
            .gens
            .values()
            .find(|g| &g.leaf_node_id == leaf)
            .map(|g| g.id.clone())
    }

    pub fn viewed_queue(&self) -> &[Queued] {
        self.viewed_generation()
            .and_then(|id| self.server.queues.get(&id))
            .map_or(&[], Vec::as_slice)
    }

    fn restore_queue(&mut self, queued: Vec<Queued>) {
        if queued.is_empty() {
            return;
        }
        let mut parts: Vec<String> = queued.into_iter().map(|q| q.text).collect();
        let draft = self.editor.take();
        if !draft.trim().is_empty() {
            parts.push(draft);
        }
        self.editor.set(&parts.join("\n\n"));
    }

    fn dequeue(&mut self) {
        let Some(id) = self.viewed_generation() else {
            return;
        };
        if self.server.queues.get(&id).is_none_or(Vec::is_empty) {
            return;
        }
        self.send(Request::Dequeue { generation: id }, Pending::Restore);
    }

    fn abort_viewed(&mut self) -> bool {
        let Some(id) = self.viewed_generation() else {
            return false;
        };
        self.send(Request::Abort { generation: id }, Pending::Restore);
        true
    }

    fn track(&mut self, node: &Node) {
        if let Some(call) = running_tool(node) {
            self.chat.tool_started.entry(call).or_insert_with(Instant::now);
        }
        if let Some(label) = self.chat.tps_track.as_mut().and_then(|t| t.observe(node)) {
            self.chat.tps = Some(label);
        }
    }

    fn load_path(&mut self) {
        match self.chat.cursor.clone() {
            None => self.chat.conv.set(None, vec![]),
            Some(id) => {
                self.chat.conv.mark_loading();
                self.send(Request::Path { node: id.clone() }, Pending::Path(id));
            }
        }
    }

    fn set_cursor(&mut self, cursor: Option<NodeId>, follow: bool) {
        self.chat.follow = follow;
        if self.chat.cursor != cursor {
            self.chat.conv.clear_notices();
        }
        if self.chat.cursor != cursor || !self.chat.conv.is_loaded_for(&cursor) {
            self.chat.cursor = cursor;
            self.load_path();
        }
    }

    pub fn on_hello(&mut self, hello: Hello) {
        self.server.workspace = hello.workspace;
        self.server.models = hello.models;
        self.server.pins = hello.pins;
        self.server.queues = hello.queues;
        self.server.goal = hello.goal;
        self.server.subagents = hello.subagents;
        self.server.gens = hello
            .generations
            .into_iter()
            .map(|g| (g.id.clone(), g))
            .collect();
        self.cache.children(None);
        self.load_path();
        self.send(
            Request::Attach {
                session: self.settings.session.clone(),
            },
            Pending::Attach,
        );
        self.refresh_pin();
        self.request_usage(true);
        let model = self.settings.model.clone();
        self.warn_unpinned(&model, "/or-model");
    }

    pub fn on_incoming(&mut self, msg: Incoming) -> Option<String> {
        match msg {
            Incoming::Response { id, result } => {
                if let Some(pending) = self.net.pending.remove(&id) {
                    self.on_response(pending, result);
                }
            }
            Incoming::Event(event) => self.on_event(event),
            Incoming::Error(e) => return Some(e),
        }
        None
    }

    fn on_submitted(&mut self, submitted: Submitted) {
        self.runs.submitted(&submitted.generation.id);
        let Submitted {
            user,
            generation,
            notice,
        } = submitted;
        if let Some(notice) = notice {
            self.info(notice);
        }
        let stale = self
            .cache
            .nodes
            .get(&user.id)
            .is_some_and(|s| s.status != user.status)
            || self.server.finished_leaf.contains_key(&generation.id);
        self.chat.tps_track = Some(TpsTrack::new(user.id.clone()));
        self.cache.put(user.summary());
        let leaf = self
            .server
            .gens
            .get(&generation.id)
            .map(|g| g.leaf_node_id.clone())
            .or_else(|| self.server.finished_leaf.get(&generation.id).cloned())
            .unwrap_or_else(|| user.id.clone());
        self.chat.follow = true;
        if leaf == user.id && !stale && self.chat.conv.is_loaded_for(&user.parent_id) {
            self.chat.cursor = Some(user.id.clone());
            self.chat.conv.push(user);
        } else {
            self.chat.cursor = Some(leaf);
            self.load_path();
        }
    }

    fn on_response(&mut self, pending: Pending, result: Result<Response, String>) {
        match (pending, result) {
            (Pending::Cache(key, epoch), result) => self.on_cache(key, epoch, result),
            (Pending::Path(id), Ok(Response::Path(nodes))) => {
                for n in &nodes[fork_context_len(&nodes)..] {
                    self.cache.put(n.summary());
                    self.track(n);
                }
                if self.chat.cursor.as_ref() == Some(&id) {
                    self.chat.conv.set(Some(id), nodes);
                    self.sync_tasks();
                }
            }
            (Pending::Path(id), Err(e)) => {
                if self.chat.cursor.as_ref() == Some(&id) {
                    self.chat.conv.set(Some(id), vec![]);
                }
                self.error(e);
            }
            (Pending::Subagents, Ok(Response::Summaries(roots))) => {
                for root in roots {
                    if let Some(spawn) = &root.spawned_by {
                        self.subagents.roots.insert(
                            (spawn.turn_id.clone(), spawn.call_id.clone()),
                            root.id.clone(),
                        );
                    }
                    let id = root.id.clone();
                    self.cache.put(root);
                    self.track_subagent(&id);
                }
            }
            (Pending::Search, Ok(Response::Summaries(hits))) => {
                for s in &hits {
                    self.cache.put(s.clone());
                }
                self.graph.hits = hits;
                self.graph.hit_idx = 0;
                if self.graph.hits.is_empty() {
                    self.info("No matches");
                } else {
                    self.jump_to_hit();
                }
            }
            (Pending::EditResend, Ok(Response::Node(node))) => {
                match node.as_ref().and_then(Node::user_text) {
                    Some(text) => self.editor.set(text),
                    None => self.error("Message no longer exists"),
                }
            }
            (Pending::Attach, Ok(Response::Sandboxes(list))) => {
                self.server.sandboxes = list;
                self.pick_default_sandbox();
            }
            (Pending::Endpoints, Ok(Response::Endpoints(list))) => self.on_endpoints(list),
            (Pending::Usage, Ok(Response::Usage(info))) => self.on_usage(info),
            (Pending::Usage, Err(_)) => self.usage.fail(),
            (Pending::RefreshPin, Ok(Response::PinCost(change))) => {
                if let Some(change) = change {
                    self.on_pin_cost(change);
                }
            }
            (Pending::Complete { word, snap }, Ok(Response::Completions(items))) => {
                self.on_completions(word, snap, items)
            }
            (Pending::Complete { .. }, Err(_)) => {}
            (Pending::Restore, Ok(Response::Dequeued(queued))) => self.restore_queue(queued),
            (
                Pending::Goal | Pending::GoalStart | Pending::Submit { .. },
                Ok(Response::Submitted(submitted)),
            ) => self.on_submitted(submitted),
            (Pending::GoalStart, Err(e)) => {
                self.runs.goal = false;
                self.error(e);
            }
            (Pending::Submit { text, reset }, Err(e)) => {
                if self.editor.is_empty() {
                    self.editor.set(&text);
                }
                self.chat.clear_next |= reset;
                self.error(e);
            }
            (Pending::Queue(text), Err(e)) => {
                self.restore_queue(vec![Queued {
                    kind: QueueKind::Steer,
                    text,
                }]);
                self.error(e);
            }
            (_, Ok(Response::Ok)) => {}
            (_, Ok(other)) => self.error(format!("Unexpected response from server: {other:?}")),
            (_, Err(e)) => self.error(e),
        }
    }

    fn on_cache(&mut self, key: CacheKey, epoch: u64, result: Result<Response, String>) {
        if !self.cache.accept(&key, epoch) {
            return;
        }
        match (key, result) {
            (CacheKey::Exchange(id), Ok(Response::Exchange(view))) => {
                for s in &view.chain {
                    self.note_progress(s);
                }
                self.cache.store_exchange(id, view);
            }
            (key @ (CacheKey::Children(_) | CacheKey::Ancestors(_)), Ok(Response::Summaries(list))) => {
                self.cache.store_ids(key, list)
            }
            (key, result) => {
                match result {
                    Err(e) => self.error(e),
                    Ok(other) => self.error(format!("Unexpected response from server: {other:?}")),
                }
                self.cache.store_empty(key);
            }
        }
        if self.graph.descend && matches!(self.screen, Screen::Graph) {
            self.graph_bottom();
        }
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::NodeCreated(node) => self.on_created(node),
            Event::NodeUpdated(node) => {
                let summary = node.summary();
                self.note_progress(&summary);
                self.cache.put(summary);
                self.track(&node);
                self.chat.conv.update(node);
            }
            Event::GenerationStarted(g) => {
                self.server.gens.insert(g.id.clone(), g);
            }
            Event::GenerationFinished(g) => self.on_finished(g),
            Event::QueueChanged { generation, queue } => {
                if queue.is_empty() {
                    self.server.queues.remove(&generation);
                } else {
                    self.server.queues.insert(generation, queue);
                }
            }
            Event::SandboxReady(info) | Event::SandboxGone(info) => self.sandbox_event(info),
            Event::GoalChanged { goal, notice } => {
                self.runs.goal &= goal.is_some();
                self.server.goal = goal;
                if let Some(notice) = notice {
                    self.info(notice);
                }
            }
            Event::ModelsChanged { models } => self.on_models(models),
            Event::Resync => {
                self.cache.clear();
                self.cache.children(None);
                self.load_path();
            }
        }
    }

    fn on_finished(&mut self, g: Generation) {
        self.note_finished(&g);
        self.server.gens.remove(&g.id);
        self.server.queues.remove(&g.id);
        self.server
            .finished_leaf
            .insert(g.id.clone(), g.leaf_node_id.clone());
        if g.state == GenerationState::Error {
            let error = g.error.unwrap_or_else(|| "Generation failed".to_string());
            let shown = self
                .chat
                .conv
                .nodes
                .iter()
                .any(|n| n.turn().and_then(|t| t.error.as_ref()) == Some(&error));
            if !shown {
                self.error(error);
            }
        }
        if g.model == self.settings.model {
            self.request_usage(true);
        }
    }

    fn on_created(&mut self, node: Node) {
        if let Some(spawn) = &node.spawned_by {
            self.subagents.roots.insert(
                (spawn.turn_id.clone(), spawn.call_id.clone()),
                node.id.clone(),
            );
            self.subagents.progress.entry(node.id.clone()).or_default();
        }
        self.note_progress(&node.summary());
        let graph_parent = node
            .parent_id
            .clone()
            .or_else(|| node.spawned_by.as_ref().map(|s| s.turn_id.clone()));
        self.cache
            .insert_child(&graph_parent, &node.id, node.spawned_by.is_some());

        match node.kind() {
            NodeKind::Turn => {
                if let Some(ex) = self.cache.exchange_mut(&node.exchange_root_id)
                    && !ex.chain.contains(&node.id)
                {
                    ex.chain.push(node.id.clone());
                }
                for g in self.server.gens.values_mut() {
                    if g.root_user_id == node.exchange_root_id {
                        g.leaf_node_id = node.id.clone();
                    }
                }
            }
            NodeKind::User => {
                if let Some(parent) = &graph_parent {
                    match self.cache.nodes.get(parent).map(|p| p.exchange_root_id.clone()) {
                        Some(root) => self.cache.invalidate(CacheKey::Exchange(root)),
                        None => self.cache.invalidate_exchanges(),
                    }
                }
            }
        }

        let queued = node.kind() == NodeKind::User
            && node.parent_id == self.chat.cursor
            && (self.viewed_generation().is_some() || self.server.goal.is_some());
        if queued && self.chat.follow {
            self.chat.tps_track = Some(TpsTrack::new(node.id.clone()));
        }

        self.cache.put(node.summary());
        self.track(&node);

        if self.chat.follow
            && (node.kind() == NodeKind::Turn || queued)
            && node.parent_id == self.chat.cursor
        {
            self.chat.cursor = Some(node.id.clone());
            if self.chat.conv.nodes.last().map(|n| &n.id) == node.parent_id.as_ref() {
                self.chat.conv.push(node);
            } else {
                self.load_path();
            }
        }
    }

    pub fn tick(&mut self) {
        if self.usage.due() {
            self.request_usage(false);
        }
        let untracked: Vec<NodeId> = self
            .chat
            .conv
            .task_calls()
            .into_iter()
            .filter(|c| c.pending)
            .filter_map(|c| self.subagents.roots.get(&(c.turn_id, c.call_id)).cloned())
            .filter(|root| !self.subagents.progress.contains_key(root))
            .collect();
        for root in untracked {
            self.track_subagent(&root);
        }
    }

    pub fn place_graph(&mut self, layout: Vec<Slot>, off: (isize, isize)) {
        self.graph.layout = layout;
        self.graph.off = off;
    }

    fn sync_tasks(&mut self) {
        let mut missing = HashSet::new();
        for call in self.chat.conv.task_calls() {
            let key = (call.turn_id.clone(), call.call_id.clone());
            match call.subagent {
                Some(root) => {
                    self.subagents.roots.insert(key, root);
                }
                None if call.pending && !self.subagents.roots.contains_key(&key) => {
                    missing.insert(call.turn_id);
                }
                None => {}
            }
        }
        for turn in missing {
            self.send(Request::Subagents { turn }, Pending::Subagents);
        }
    }

    fn note_progress(&mut self, summary: &NodeSummary) {
        if let Some(progress) = self.subagents.progress.get_mut(&summary.exchange_root_id) {
            progress.note(summary);
        }
    }

    fn track_subagent(&mut self, root: &NodeId) {
        if self.subagents.progress.contains_key(root) {
            return;
        }
        self.subagents.progress.insert(root.clone(), Progress::default());
        self.cache.invalidate(CacheKey::Exchange(root.clone()));
        self.cache.exchange(root);
    }

    pub fn task_progress(&self) -> Tasks {
        self.chat
            .conv
            .task_calls()
            .into_iter()
            .filter(|c| c.pending)
            .filter_map(|call| {
                let key = (call.turn_id, call.call_id);
                let root = self.subagents.roots.get(&key)?;
                let progress = self.subagents.progress.get(root)?;
                Some((key, progress.label()))
            })
            .collect()
    }
}
