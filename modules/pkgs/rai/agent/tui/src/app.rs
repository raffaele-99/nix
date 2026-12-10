use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use rai_client::{Connection, Incoming};
use rai_protocol::{
    Completion, CostChange, DEFAULT_THINKING, Daybreak, EndpointList, EndpointRow, Event, GoalInfo,
    Hello, INHERIT, ModelInfo, OPENROUTER, Pin, QueueKind, Queued, Request, Response, SandboxInfo,
    SandboxState, SubagentModel, Submitted, routable,
};
use rai_tree::{
    Generation, GenerationState, Node, NodeId, NodeKind, NodeStatus, NodeSummary, SandboxMode,
    ToolState, now_ms,
};
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use tokio::sync::mpsc::UnboundedSender;

use crate::{
    commands::{self, Command},
    complete::{self, Word},
    conversation::{Conversation, TaskKey, TaskProgress, Tasks, fork_context_len, running_tool},
    editor::Editor,
    editor::ViMode,
    keymap::{Action, Keymap, Mode, Out},
};

const DOUBLE_PRESS: Duration = Duration::from_millis(500);
const COST_REFRESH_MS: i64 = 24 * 60 * 60 * 1000;

struct TpsTrack {
    root: NodeId,
    first: HashMap<NodeId, Instant>,
    done: HashSet<NodeId>,
    output: u64,
    ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CacheKey {
    Children(Option<NodeId>),
    Exchange(NodeId),
    Ancestors(NodeId),
}

enum Pending {
    Cache(CacheKey, u64),
    Path(NodeId),
    Search,
    EditResend,
    Attach,
    Restore,
    Queue(String),
    Endpoints,
    Pin,
    RefreshPin,
    Subagents,
    Goal,
    Complete {
        word: Word,
        text: String,
        cursor: usize,
    },
}

pub enum Local {
    Submitted {
        text: String,
        reset: bool,
        result: Result<Submitted, String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelTarget {
    Main,
    Subagent,
}

pub struct ModelChoice<'a> {
    pub choice: SubagentModel,
    pub info: Option<&'a ModelInfo>,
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

struct Back {
    cursor: Option<NodeId>,
    follow: bool,
    generation: Option<String>,
}

pub struct CommandMenu {
    pub matches: Vec<&'static Command>,
    pub selected: usize,
}

pub struct PathMenu {
    word: Word,
    text: String,
    cursor: usize,
    pub items: Vec<Completion>,
    pub selected: usize,
}

#[derive(Clone, Default)]
pub struct Exchange {
    pub chain: Vec<NodeId>,
    pub forks: Vec<NodeId>,
}

#[derive(Default)]
pub struct Cache {
    pub nodes: HashMap<NodeId, NodeSummary>,
    pub children: HashMap<Option<NodeId>, Vec<NodeId>>,
    pub exchanges: HashMap<NodeId, Exchange>,
    pub ancestors: HashMap<NodeId, Vec<NodeId>>,
    inflight: HashSet<CacheKey>,
    epochs: HashMap<CacheKey, u64>,
}

impl Cache {
    fn invalidate(&mut self, key: CacheKey) {
        match &key {
            CacheKey::Children(p) => {
                self.children.remove(p);
            }
            CacheKey::Exchange(id) => {
                self.exchanges.remove(id);
            }
            CacheKey::Ancestors(id) => {
                self.ancestors.remove(id);
            }
        }
        self.inflight.remove(&key);
        *self.epochs.entry(key).or_default() += 1;
    }

    fn invalidate_all_exchanges(&mut self) {
        let keys: Vec<NodeId> = self.exchanges.keys().cloned().collect();
        for id in keys {
            self.invalidate(CacheKey::Exchange(id));
        }
        let inflight: Vec<CacheKey> = self
            .inflight
            .iter()
            .filter(|k| matches!(k, CacheKey::Exchange(_)))
            .cloned()
            .collect();
        for key in inflight {
            self.invalidate(key);
        }
    }

    fn clear(&mut self) {
        self.nodes.clear();
        self.children.clear();
        self.exchanges.clear();
        self.ancestors.clear();
        self.inflight.clear();
        for epoch in self.epochs.values_mut() {
            *epoch += 1;
        }
    }

    fn put(&mut self, s: NodeSummary) {
        self.nodes.insert(s.id.clone(), s);
    }
}

pub struct App {
    conn: Arc<Connection>,
    local: UnboundedSender<Local>,
    pending: HashMap<u64, Pending>,
    session: Option<String>,
    default_mode: SandboxMode,
    pub sandboxes: Vec<SandboxInfo>,
    pub sandbox: Option<String>,
    pub keymap: Keymap,
    pub mode: Mode,
    pub detailed: bool,
    pub expanded: bool,
    pub show_thinking: bool,
    pub cursor: Option<NodeId>,
    pub follow: bool,
    pub conv: Conversation,
    pub editor: Editor,
    command_sel: Option<(String, usize)>,
    path_menu: Option<PathMenu>,
    pub tree_sel: Option<NodeId>,
    pub graph_descend: bool,
    pub graph_off: (isize, isize),
    pub graph_msg: Option<(String, bool)>,
    pub graph_layout: Vec<crate::graph::Slot>,
    pub graph_memory: HashMap<Option<NodeId>, NodeId>,
    pub tool_started: HashMap<String, Instant>,
    tps_track: Option<TpsTrack>,
    pub tps: Option<String>,
    last_ctrl_c: Option<Instant>,
    pub search_input: String,
    pub hits: Vec<NodeSummary>,
    pub hit_idx: usize,
    pub cache: Cache,
    pub gens: HashMap<String, Generation>,
    pub queues: HashMap<String, Vec<Queued>>,
    finished_leaf: HashMap<String, NodeId>,
    pub workspace: String,
    pub models: Vec<ModelInfo>,
    pub model: String,
    pub thinking: String,
    pub daybreak: Option<Daybreak>,
    last_daybreak: Daybreak,
    pub subagent_model: SubagentModel,
    pub model_target: ModelTarget,
    pub model_filter: String,
    pub model_sel: usize,
    model_return: Mode,
    task_roots: HashMap<TaskKey, NodeId>,
    progress: HashMap<NodeId, Progress>,
    back: Vec<Back>,
    pub pins: HashMap<String, Pin>,
    pub endpoints: Vec<EndpointRow>,
    pub endpoint_model: String,
    pub endpoint_filter: String,
    pub endpoint_sel: usize,
    pub endpoint_view_only: bool,
    endpoint_return: Mode,
    pub quit: bool,
    pub yank: Option<String>,
    pub goal: Option<GoalInfo>,
    pub goal_limit: Option<f64>,
    default_goal: Option<String>,
    pub clear_next: bool,
}

impl App {
    pub fn new(
        conn: Arc<Connection>,
        local: UnboundedSender<Local>,
        session: Option<String>,
        default_mode: SandboxMode,
        model: String,
        daybreak: Option<Daybreak>,
        subagent_model: SubagentModel,
        default_goal: Option<String>,
        goal_limit: Option<f64>,
    ) -> App {
        App {
            conn,
            local,
            pending: HashMap::new(),
            session,
            default_mode,
            sandboxes: vec![],
            sandbox: None,
            keymap: Keymap::new(),
            mode: Mode::Insert,
            detailed: false,
            expanded: false,
            show_thinking: true,
            cursor: None,
            follow: false,
            conv: Conversation::default(),
            editor: Editor::default(),
            command_sel: None,
            path_menu: None,
            tree_sel: None,
            graph_descend: false,
            graph_off: (0, 0),
            graph_msg: None,
            graph_layout: vec![],
            graph_memory: HashMap::new(),
            tool_started: HashMap::new(),
            tps_track: None,
            tps: None,
            last_ctrl_c: None,
            search_input: String::new(),
            hits: vec![],
            hit_idx: 0,
            cache: Cache::default(),
            gens: HashMap::new(),
            queues: HashMap::new(),
            finished_leaf: HashMap::new(),
            workspace: String::new(),
            models: vec![],
            model,
            thinking: DEFAULT_THINKING.to_string(),
            daybreak,
            last_daybreak: daybreak.unwrap_or(Daybreak::Blue),
            subagent_model,
            model_target: ModelTarget::Main,
            model_filter: String::new(),
            model_sel: 0,
            model_return: Mode::Insert,
            task_roots: HashMap::new(),
            progress: HashMap::new(),
            back: vec![],
            pins: HashMap::new(),
            endpoints: vec![],
            endpoint_model: String::new(),
            endpoint_filter: String::new(),
            endpoint_sel: 0,
            endpoint_view_only: false,
            endpoint_return: Mode::Insert,
            quit: false,
            yank: None,
            goal: None,
            goal_limit,
            default_goal,
            clear_next: false,
        }
    }

    fn send(&mut self, request: Request, pending: Pending) {
        let id = self.conn.send(request);
        self.pending.insert(id, pending);
    }

    fn info(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        if self.in_graph() {
            self.graph_msg = Some((msg, false));
        } else {
            self.conv.notice(msg, false);
        }
    }

    fn error(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        if self.in_graph() {
            self.graph_msg = Some((msg.clone(), true));
        }
        self.conv.notice(msg, true);
    }

    pub fn in_graph(&self) -> bool {
        matches!(self.mode, Mode::Graph | Mode::Search)
    }

    pub fn busy(&self) -> bool {
        self.viewed_generation().is_some()
            || self.conv.nodes.last().is_some_and(|n| n.status.is_running())
    }

    fn viewed_generation(&self) -> Option<String> {
        let leaf = match self.conv.spawned_by() {
            Some(spawn) => &spawn.turn_id,
            None => &self.conv.nodes.last()?.id,
        };
        self.gens
            .values()
            .find(|g| &g.leaf_node_id == leaf)
            .map(|g| g.id.clone())
    }

    pub fn viewed_queue(&self) -> &[Queued] {
        self.viewed_generation()
            .and_then(|id| self.queues.get(&id))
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
        if self.queues.get(&id).is_none_or(Vec::is_empty) {
            return;
        }
        self.send(Request::Dequeue { generation: id }, Pending::Restore);
    }

    pub fn selected_sandbox(&self) -> Option<&SandboxInfo> {
        let id = self.sandbox.as_ref()?;
        self.sandboxes.iter().find(|s| &s.id == id)
    }

    fn pick_default_sandbox(&mut self) {
        if self.selected_sandbox().is_some() {
            return;
        }
        self.sandbox = self
            .sandboxes
            .iter()
            .find(|s| s.mode == self.default_mode)
            .or_else(|| self.sandboxes.first())
            .map(|s| s.id.clone());
    }

    fn cycle_sandbox(&mut self) {
        if self.sandboxes.is_empty() {
            self.error("No sandboxes available");
            return;
        }
        if self.sandboxes.iter().all(|s| s.mode == SandboxMode::None) {
            self.error("This workspace has no sandboxes");
            return;
        }
        let pos = self
            .sandbox
            .as_ref()
            .and_then(|id| self.sandboxes.iter().position(|s| &s.id == id));
        let next = pos.map_or(0, |p| (p + 1) % self.sandboxes.len());
        let label = self.sandboxes[next].mode.label();
        self.sandbox = Some(self.sandboxes[next].id.clone());
        self.info(format!("Sandbox: {label}"));
    }

    pub fn effective_thinking(&self) -> String {
        match self.current_model() {
            Some(model) => model.clamp_thinking(&self.thinking),
            None => self.thinking.clone(),
        }
    }

    fn cycle_thinking(&mut self) {
        let Some(model) = self.current_model() else {
            self.error("No model selected");
            return;
        };
        if !model.reasoning() {
            self.info("Thinking: off (the model does not support thinking)");
            return;
        }
        let next = model.next_thinking(&self.effective_thinking());
        self.thinking = next.clone();
        self.info(format!("Thinking: {next}"));
    }

    pub fn daybreak_label(&self) -> Option<String> {
        let program = self.daybreak?.as_str();
        let sent = self.current_model().is_some_and(ModelInfo::supports_daybreak);
        Some(if sent {
            format!("daybreak:{program}")
        } else {
            format!("daybreak:{program} (n/a)")
        })
    }

    fn set_daybreak(&mut self, args: &[&str]) {
        let next = match args {
            [] => match self.daybreak {
                Some(_) => None,
                None => Some(self.last_daybreak),
            },
            ["off"] => None,
            [program] => match Daybreak::parse(program) {
                Some(program) => Some(program),
                None => {
                    self.error(format!(
                        "Unknown Daybreak option '{program}'; use blue, red or off"
                    ));
                    return;
                }
            },
            _ => {
                self.error("/daybreak takes at most one argument: blue, red or off");
                return;
            }
        };
        if let Some(program) = next {
            self.last_daybreak = program;
        }
        self.daybreak = next;
        match (next, self.current_model()) {
            (None, _) => self.info("Daybreak off"),
            (Some(program), Some(model)) if model.supports_daybreak() => {
                self.info(format!("Daybreak {}", program.as_str()))
            }
            (Some(program), _) => self.info(format!(
                "Daybreak {} (not sent for {})",
                program.as_str(),
                self.model
            )),
        }
    }

    fn sandbox_event(&mut self, info: SandboxInfo) {
        let state = info.state;
        let mode = info.mode;
        match self.sandboxes.iter_mut().find(|s| s.id == info.id) {
            Some(existing) => *existing = info,
            None => {
                self.sandboxes.push(info);
                self.sandboxes.sort_by_key(|s| s.mode as u8);
            }
        }
        self.pick_default_sandbox();
        if state == SandboxState::Gone {
            if mode == SandboxMode::Session {
                self.error("Sandbox gone");
            } else {
                self.error(format!("Sandbox {} exited, restarting", mode.label()));
            }
        }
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
            self.tool_started.entry(call).or_insert_with(Instant::now);
        }
        let Some(track) = &mut self.tps_track else {
            return;
        };
        let Some(turn) = node.turn() else {
            return;
        };
        if node.exchange_root_id != track.root {
            return;
        }
        if turn.message.has_content() {
            track.first.entry(node.id.clone()).or_insert_with(Instant::now);
        }
        if node.status == NodeStatus::Streaming || track.done.contains(&node.id) {
            return;
        }
        let (Some(first), Some(usage)) = (track.first.get(&node.id), turn.message.usage()) else {
            return;
        };
        let ms = first.elapsed().as_millis() as u64;
        if usage.output == 0 || ms == 0 {
            return;
        }
        track.done.insert(node.id.clone());
        track.output += usage.output;
        track.ms += ms;
        let tps = usage.output as f64 / (ms as f64 / 1000.0);
        let avg = track.output as f64 / (track.ms as f64 / 1000.0);
        self.tps = Some(format!("{tps:.1}tps ({avg:.1} avg)"));
    }

    fn request(&mut self, key: CacheKey) {
        if self.cache.inflight.contains(&key) {
            return;
        }
        self.cache.inflight.insert(key.clone());
        let epoch = *self.cache.epochs.entry(key.clone()).or_default();
        let request = match &key {
            CacheKey::Children(parent) => Request::Children {
                parent: parent.clone(),
            },
            CacheKey::Exchange(id) => Request::Exchange {
                user_id: id.clone(),
            },
            CacheKey::Ancestors(id) => Request::PathSummaries { node: id.clone() },
        };
        self.send(request, Pending::Cache(key, epoch));
    }

    pub fn children_of(&mut self, parent: Option<&NodeId>) -> Option<Vec<NodeId>> {
        let key = parent.cloned();
        match self.cache.children.get(&key) {
            Some(c) => Some(c.clone()),
            None => {
                self.request(CacheKey::Children(key));
                None
            }
        }
    }

    pub fn exchange(&mut self, id: &NodeId) -> Option<Exchange> {
        match self.cache.exchanges.get(id) {
            Some(e) => Some(e.clone()),
            None => {
                self.request(CacheKey::Exchange(id.clone()));
                None
            }
        }
    }

    pub fn ancestors(&mut self, id: &NodeId) -> Option<Vec<NodeId>> {
        match self.cache.ancestors.get(id) {
            Some(a) => Some(a.clone()),
            None => {
                self.request(CacheKey::Ancestors(id.clone()));
                None
            }
        }
    }

    pub fn tree_parent(&mut self, id: &NodeId) -> Option<Option<NodeId>> {
        let Some(s) = self.cache.nodes.get(id) else {
            self.ancestors(id);
            return None;
        };
        let Some(parent) = s
            .parent_id
            .clone()
            .or_else(|| s.spawned_by.as_ref().map(|spawn| spawn.turn_id.clone()))
        else {
            return Some(None);
        };
        if self.detailed {
            return Some(Some(parent));
        }
        match self.cache.nodes.get(&parent) {
            Some(p) => Some(Some(p.exchange_root_id.clone())),
            None => {
                self.ancestors(id);
                None
            }
        }
    }

    pub fn tree_children(&mut self, item: Option<&NodeId>) -> Option<Vec<NodeId>> {
        match item {
            None => self.children_of(None),
            Some(id) if self.detailed => self.children_of(Some(id)),
            Some(id) => self.exchange(id).map(|e| e.forks),
        }
    }

    fn tree_siblings(&mut self, id: &NodeId) -> Option<Vec<NodeId>> {
        let parent = self.tree_parent(id)?;
        self.tree_children(parent.as_ref())
    }

    pub fn active_markers(&mut self) -> HashSet<NodeId> {
        let roots: Vec<NodeId> = self.gens.values().map(|g| g.root_user_id.clone()).collect();
        let mut set = HashSet::new();
        for root in roots {
            if let Some(anc) = self.ancestors(&root) {
                set.extend(anc);
            }
        }
        set
    }

    fn load_path(&mut self) {
        match self.cursor.clone() {
            None => self.conv.set(None, vec![]),
            Some(id) => {
                self.conv.loading_for(Some(id.clone()));
                self.send(Request::Path { node: id.clone() }, Pending::Path(id));
            }
        }
    }

    fn set_cursor(&mut self, cursor: Option<NodeId>, follow: bool) {
        self.follow = follow;
        if self.cursor != cursor {
            self.redraw_chat();
        }
        if self.cursor != cursor || !self.conv.is_loaded_for(&cursor) {
            self.cursor = cursor;
            self.load_path();
        }
    }

    pub fn on_hello(&mut self, hello: Hello) {
        self.workspace = hello.workspace;
        self.models = hello.models;
        self.pins = hello.pins;
        self.queues = hello.queues;
        self.goal = hello.goal;
        self.gens = hello
            .generations
            .into_iter()
            .map(|g| (g.id.clone(), g))
            .collect();
        self.children_of(None);
        self.load_path();
        self.send(
            Request::Attach {
                session: self.session.clone(),
            },
            Pending::Attach,
        );
        self.refresh_pin();
        if self.current_model().is_some_and(routable) && !self.pins.contains_key(&self.model) {
            self.error(format!(
                "No OpenRouter provider pinned for {}. Run /or-model to pin one.",
                self.model
            ));
        }
    }

    pub fn on_incoming(&mut self, msg: Incoming) -> Option<String> {
        match msg {
            Incoming::Response { id, result } => {
                if let Some(pending) = self.pending.remove(&id) {
                    self.on_response(pending, result);
                }
            }
            Incoming::Event(event) => self.on_event(event),
            Incoming::Error(e) => return Some(e),
        }
        None
    }

    pub fn on_local(&mut self, msg: Local) {
        match msg {
            Local::Submitted {
                result: Ok(submitted),
                ..
            } => self.on_submitted(submitted),
            Local::Submitted {
                text,
                reset,
                result: Err(e),
            } => {
                if self.editor.is_empty() {
                    self.editor.set(&text);
                }
                self.clear_next |= reset;
                self.error(e);
            }
        }
    }

    fn on_submitted(&mut self, submitted: Submitted) {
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
            || self.finished_leaf.contains_key(&generation.id);
        self.tps_track = Some(TpsTrack {
            root: user.id.clone(),
            first: HashMap::new(),
            done: HashSet::new(),
            output: 0,
            ms: 0,
        });
        self.cache.put(user.summary());
        let leaf = self
            .gens
            .get(&generation.id)
            .map(|g| g.leaf_node_id.clone())
            .or_else(|| self.finished_leaf.get(&generation.id).cloned())
            .unwrap_or_else(|| user.id.clone());
        self.follow = true;
        if leaf == user.id && !stale && self.conv.is_loaded_for(&user.parent_id) {
            let mut nodes = self.conv.nodes.clone();
            nodes.push(user.clone());
            self.cursor = Some(user.id.clone());
            self.conv.set(Some(user.id), nodes);
        } else {
            self.cursor = Some(leaf);
            self.load_path();
        }
    }

    fn on_response(&mut self, pending: Pending, result: Result<Response, String>) {
        match (pending, result) {
            (Pending::Cache(key, epoch), result) => {
                if self.cache.epochs.get(&key).copied().unwrap_or(0) != epoch {
                    return;
                }
                self.cache.inflight.remove(&key);
                match (key, result) {
                    (CacheKey::Children(parent), Ok(Response::Summaries(list))) => {
                        let ids = list.iter().map(|s| s.id.clone()).collect();
                        for s in list {
                            self.cache.put(s);
                        }
                        self.cache.children.insert(parent, ids);
                    }
                    (CacheKey::Exchange(id), Ok(Response::Exchange(view))) => {
                        for s in &view.chain {
                            self.note_progress(s);
                        }
                        let ex = Exchange {
                            chain: view.chain.iter().map(|s| s.id.clone()).collect(),
                            forks: view.forks.iter().map(|s| s.id.clone()).collect(),
                        };
                        for s in view.chain.into_iter().chain(view.forks) {
                            self.cache.put(s);
                        }
                        self.cache.exchanges.insert(id, ex);
                    }
                    (CacheKey::Ancestors(id), Ok(Response::Summaries(list))) => {
                        let ids = list.iter().map(|s| s.id.clone()).collect();
                        for s in list {
                            self.cache.put(s);
                        }
                        self.cache.ancestors.insert(id, ids);
                    }
                    (key, result) => {
                        if let Err(e) = result {
                            self.error(e);
                        }
                        match key {
                            CacheKey::Children(p) => {
                                self.cache.children.insert(p, vec![]);
                            }
                            CacheKey::Exchange(id) => {
                                self.cache.exchanges.insert(id, Exchange::default());
                            }
                            CacheKey::Ancestors(id) => {
                                self.cache.ancestors.insert(id, vec![]);
                            }
                        }
                    }
                }
                if self.graph_descend && self.mode == Mode::Graph {
                    self.graph_bottom();
                }
            }
            (Pending::Path(id), Ok(Response::Path(nodes))) => {
                for n in &nodes[fork_context_len(&nodes)..] {
                    self.cache.put(n.summary());
                    self.track(n);
                }
                if self.cursor.as_ref() == Some(&id) {
                    self.conv.set(Some(id), nodes);
                    self.sync_tasks();
                }
            }
            (Pending::Subagents, Ok(Response::Summaries(roots))) => {
                for root in roots {
                    if let Some(spawn) = &root.spawned_by {
                        self.task_roots.insert(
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
                self.hits = hits;
                self.hit_idx = 0;
                if self.hits.is_empty() {
                    self.info("No matches");
                } else {
                    self.jump_to_hit();
                }
            }
            (Pending::EditResend, Ok(Response::Node(Some(node)))) => {
                if let Some(text) = node.user_text() {
                    self.editor.set(text);
                }
            }
            (Pending::Attach, Ok(Response::Sandboxes(list))) => {
                self.sandboxes = list;
                self.pick_default_sandbox();
            }
            (Pending::Endpoints, Ok(Response::Endpoints(list))) => self.on_endpoints(list),
            (Pending::RefreshPin, Ok(Response::PinCost(change))) => {
                if let Some(change) = change {
                    self.on_pin_cost(change);
                }
            }
            (Pending::Complete { word, text, cursor }, Ok(Response::Completions(items))) => {
                self.on_completions(word, text, cursor, items)
            }
            (Pending::Complete { .. }, _) => {}
            (Pending::Restore, Ok(Response::Dequeued(queued))) => self.restore_queue(queued),
            (Pending::Goal, Ok(Response::Submitted(submitted))) => self.on_submitted(submitted),
            (Pending::Queue(text), Err(e)) => {
                self.restore_queue(vec![Queued {
                    kind: QueueKind::Steer,
                    text,
                }]);
                self.error(e);
            }
            (_, Err(e)) => self.error(e),
            _ => {}
        }
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::NodeCreated(node) => self.on_created(node),
            Event::NodeUpdated(node) => {
                self.note_progress(&node.summary());
                self.cache.put(node.summary());
                self.track(&node);
                self.conv.update(node);
            }
            Event::GenerationStarted(g) => {
                self.gens.insert(g.id.clone(), g);
            }
            Event::GenerationFinished(g) => {
                self.gens.remove(&g.id);
                self.queues.remove(&g.id);
                self.finished_leaf.insert(g.id.clone(), g.leaf_node_id.clone());
                if g.state == GenerationState::Error {
                    let error = g.error.unwrap_or_else(|| "Generation failed".to_string());
                    let shown = self
                        .conv
                        .nodes
                        .iter()
                        .any(|n| n.turn().and_then(|t| t.error.as_ref()) == Some(&error));
                    if !shown {
                        self.error(error);
                    }
                }
            }
            Event::QueueChanged { generation, queue } => {
                if queue.is_empty() {
                    self.queues.remove(&generation);
                } else {
                    self.queues.insert(generation, queue);
                }
            }
            Event::SandboxReady(info) | Event::SandboxGone(info) => self.sandbox_event(info),
            Event::GoalChanged { goal, notice } => {
                self.goal = goal;
                if let Some(notice) = notice {
                    self.info(notice);
                }
            }
            Event::Resync => {
                self.cache.clear();
                self.children_of(None);
                self.load_path();
            }
        }
    }

    fn on_created(&mut self, node: Node) {
        if let Some(spawn) = &node.spawned_by {
            self.task_roots.insert(
                (spawn.turn_id.clone(), spawn.call_id.clone()),
                node.id.clone(),
            );
            self.progress.entry(node.id.clone()).or_default();
        }
        self.note_progress(&node.summary());
        let graph_parent = node
            .parent_id
            .clone()
            .or_else(|| node.spawned_by.as_ref().map(|s| s.turn_id.clone()));
        if let Some(list) = self.cache.children.get(&graph_parent)
            && !list.contains(&node.id)
        {
            let at = match node.spawned_by {
                Some(_) => list.len(),
                None => list
                    .iter()
                    .position(|id| self.cache.nodes.get(id).is_some_and(|s| s.spawned_by.is_some()))
                    .unwrap_or(list.len()),
            };
            if let Some(list) = self.cache.children.get_mut(&graph_parent) {
                list.insert(at, node.id.clone());
            }
        }

        match node.kind() {
            NodeKind::Turn => {
                if let Some(ex) = self.cache.exchanges.get_mut(&node.exchange_root_id)
                    && !ex.chain.contains(&node.id)
                {
                    ex.chain.push(node.id.clone());
                }
                for g in self.gens.values_mut() {
                    if g.root_user_id == node.exchange_root_id {
                        g.leaf_node_id = node.id.clone();
                    }
                }
            }
            NodeKind::User => match &graph_parent {
                Some(parent) => match self.cache.nodes.get(parent) {
                    Some(p) => {
                        let root = p.exchange_root_id.clone();
                        self.cache.invalidate(CacheKey::Exchange(root));
                    }
                    None => self.cache.invalidate_all_exchanges(),
                },
                None => {}
            },
        }

        let queued = node.kind() == NodeKind::User
            && node.parent_id == self.cursor
            && (self.viewed_generation().is_some() || self.goal.is_some());
        if queued && self.follow {
            self.tps_track = Some(TpsTrack {
                root: node.id.clone(),
                first: HashMap::new(),
                done: HashSet::new(),
                output: 0,
                ms: 0,
            });
        }

        self.cache.put(node.summary());
        self.track(&node);

        if self.follow && (node.kind() == NodeKind::Turn || queued) && node.parent_id == self.cursor {
            self.cursor = Some(node.id.clone());
            if self.conv.nodes.last().map(|n| &n.id) == node.parent_id.as_ref() {
                let mut nodes = std::mem::take(&mut self.conv.nodes);
                nodes.push(node);
                self.conv.set(self.cursor.clone(), nodes);
            } else {
                self.load_path();
            }
        }
    }

    pub fn on_key(&mut self, ev: KeyEvent) {
        if matches!(self.mode, Mode::Normal | Mode::Visual)
            && self.editor.has_pending()
            && !self.keymap.has_pending()
        {
            self.editor.normal_key(ev);
            self.sync_mode();
            return;
        }
        let mode = if self.path_menu().is_some() {
            Mode::Completions
        } else if self.command_menu().is_some() {
            Mode::Commands
        } else {
            self.mode
        };
        for out in self.keymap.feed(mode, ev) {
            match out {
                Out::Action(action) => self.act(action, ev),
                Out::Key(key) => {
                    self.path_menu = None;
                    self.unbound(key);
                }
            }
        }
    }

    pub fn on_paste(&mut self, text: String) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let line = || text.replace('\n', " ");
        match self.mode {
            Mode::Insert | Mode::Commands | Mode::Completions => {
                self.path_menu = None;
                self.editor.insert(&text);
            }
            Mode::Search => self.search_input.push_str(&line()),
            Mode::Models => {
                self.model_filter.push_str(&line());
                self.model_sel = 0;
            }
            Mode::Endpoints => {
                self.endpoint_filter.push_str(&line());
                self.endpoint_sel = 0;
            }
            Mode::Normal | Mode::Visual | Mode::Graph => {}
        }
    }

    fn unbound(&mut self, ev: KeyEvent) {
        match self.mode {
            Mode::Insert | Mode::Commands | Mode::Completions => {
                self.editor.insert_key(ev);
            }
            Mode::Normal | Mode::Visual => {
                self.editor.normal_key(ev);
                self.sync_mode();
            }
            Mode::Search => match ev.code {
                KeyCode::Char(c) => self.search_input.push(c),
                KeyCode::Backspace => {
                    self.search_input.pop();
                }
                _ => {}
            },
            Mode::Models => match ev.code {
                KeyCode::Char(c) => {
                    self.model_filter.push(c);
                    self.model_sel = 0;
                }
                KeyCode::Backspace => {
                    self.model_filter.pop();
                    self.model_sel = 0;
                }
                _ => {}
            },
            Mode::Endpoints => match ev.code {
                KeyCode::Char(c) => {
                    self.endpoint_filter.push(c);
                    self.endpoint_sel = 0;
                }
                KeyCode::Backspace => {
                    self.endpoint_filter.pop();
                    self.endpoint_sel = 0;
                }
                _ => {}
            },
            Mode::Graph => {}
        }
    }

    fn sync_mode(&mut self) {
        if matches!(self.mode, Mode::Insert | Mode::Normal | Mode::Visual) {
            self.mode = match self.editor.mode() {
                ViMode::Insert => Mode::Insert,
                ViMode::Normal => Mode::Normal,
                ViMode::Visual | ViMode::VLine => Mode::Visual,
            };
        }
    }

    fn set_mode(&mut self, mode: Mode) {
        self.keymap.reset();
        self.graph_descend = false;
        if mode == Mode::Graph && self.mode != Mode::Search {
            self.tree_sel = self.cursor_tree_item();
            self.graph_off = (0, 0);
            self.graph_msg = None;
            self.graph_layout.clear();
            self.graph_memory.clear();
        }
        match mode {
            Mode::Insert if self.editor.mode() != ViMode::Insert => self.editor.enter_insert(),
            Mode::Normal => self.editor.escape(),
            _ => {}
        }
        self.mode = mode;
    }

    pub fn cursor_tree_item(&mut self) -> Option<NodeId> {
        let cursor = self.cursor.clone()?;
        if self.detailed {
            return Some(cursor);
        }
        let root = self
            .conv
            .nodes
            .iter()
            .find(|n| n.id == cursor)
            .map(|n| n.exchange_root_id.clone())
            .or_else(|| self.cache.nodes.get(&cursor).map(|s| s.exchange_root_id.clone()));
        Some(root.unwrap_or(cursor))
    }

    fn abort(&mut self) {
        if self.mode == Mode::Models {
            self.close_models();
            return;
        }
        if self.mode == Mode::Endpoints {
            self.close_endpoints();
            return;
        }
        if self.abort_viewed() {
            self.last_ctrl_c = None;
            return;
        }
        if self.goal.as_ref().is_some_and(|g| g.retrying) {
            self.last_ctrl_c = None;
            self.send(Request::GoalCancel, Pending::Goal);
            return;
        }
        let now = Instant::now();
        if self.last_ctrl_c.is_some_and(|t| now.duration_since(t) < DOUBLE_PRESS) {
            self.quit = true;
            return;
        }
        self.last_ctrl_c = Some(now);
        match self.mode {
            Mode::Insert | Mode::Commands | Mode::Completions | Mode::Normal | Mode::Visual => {
                self.editor.clear();
                self.set_mode(Mode::Insert);
            }
            Mode::Search => self.set_mode(Mode::Graph),
            Mode::Graph | Mode::Models | Mode::Endpoints => {}
        }
    }

    pub fn current_model(&self) -> Option<&ModelInfo> {
        self.models.iter().find(|m| m.key() == self.model)
    }

    pub fn subagent_model_info(&self) -> Option<&ModelInfo> {
        match self.subagent_model.key() {
            Some(key) => self.models.iter().find(|m| m.key() == key),
            None => self.current_model(),
        }
    }

    pub fn model_matches(&self) -> Vec<ModelChoice<'_>> {
        let filter = self.model_filter.to_lowercase();
        let matches = |key: &str| {
            let key = key.to_lowercase();
            filter.split_whitespace().all(|term| key.contains(term))
        };
        let inherit = (self.model_target == ModelTarget::Subagent && matches(INHERIT)).then_some(
            ModelChoice {
                choice: SubagentModel::Inherit,
                info: None,
            },
        );
        inherit
            .into_iter()
            .chain(self.models.iter().filter(|m| matches(&m.key())).map(|m| ModelChoice {
                choice: SubagentModel::Model(m.key()),
                info: Some(m),
            }))
            .collect()
    }

    pub fn model_selected(&self) -> SubagentModel {
        match self.model_target {
            ModelTarget::Main => SubagentModel::Model(self.model.clone()),
            ModelTarget::Subagent => self.subagent_model.clone(),
        }
    }

    fn open_models(&mut self, target: ModelTarget) {
        if self.models.is_empty() {
            self.error("No models available");
            return;
        }
        self.model_target = target;
        self.model_filter.clear();
        let selected = self.model_selected();
        self.model_sel = self
            .model_matches()
            .iter()
            .position(|m| m.choice == selected)
            .unwrap_or(0);
        self.model_return = self.mode;
        self.keymap.reset();
        self.mode = Mode::Models;
    }

    fn close_models(&mut self) {
        self.keymap.reset();
        self.mode = self.model_return;
    }

    fn move_model(&mut self, delta: isize) {
        let len = self.model_matches().len() as isize;
        if len > 0 {
            self.model_sel = (self.model_sel as isize + delta).rem_euclid(len) as usize;
        }
    }

    fn pick_model(&mut self) {
        let Some(choice) = self
            .model_matches()
            .get(self.model_sel)
            .map(|m| m.choice.clone())
        else {
            return;
        };
        self.close_models();
        let key = match (self.model_target, choice) {
            (ModelTarget::Subagent, choice) => {
                self.set_subagent_model(choice);
                return;
            }
            (ModelTarget::Main, SubagentModel::Model(key)) => key,
            (ModelTarget::Main, SubagentModel::Inherit) => return,
        };
        self.model = key.clone();
        self.info(format!("Model: {key}"));
        let pinned_model = self.current_model().is_some_and(routable);
        if pinned_model && !self.pins.contains_key(&key) {
            self.error(format!(
                "No OpenRouter provider pinned for {key}. Run /or-model to pin one."
            ));
        }
        self.refresh_pin();
    }

    fn refresh_pin(&mut self) {
        let Some(model) = self.current_model() else {
            return;
        };
        if !routable(model) {
            return;
        }
        let key = model.key();
        let stale = self.pins.get(&key).is_some_and(|pin| {
            pin.cost_at
                .is_none_or(|at| now_ms().saturating_sub(at) >= COST_REFRESH_MS)
        });
        if stale {
            self.send(Request::RefreshPin { model: key }, Pending::RefreshPin);
        }
    }

    fn on_pin_cost(&mut self, change: CostChange) {
        let Some(cost) = change.pin.cost else {
            return;
        };
        let change_text = match change.previous {
            Some(previous) => format!("{} → {}", crate::ui::cost(previous), crate::ui::cost(cost)),
            None => crate::ui::cost(cost),
        };
        self.info(format!(
            "OpenRouter estimated cost for {} ({} {}) updated: {change_text}.",
            change.model, change.pin.provider, change.pin.quant
        ));
        self.pins.insert(change.model, change.pin);
    }

    fn set_subagent_model(&mut self, choice: SubagentModel) {
        if let Some(key) = choice.key() {
            let Some(model) = self.models.iter().find(|m| m.key() == key) else {
                self.error(format!("Unknown model '{key}'"));
                return;
            };
            if routable(model) && !self.pins.contains_key(key) {
                self.error(format!(
                    "No OpenRouter provider pinned for {key}. Run /or-model subagent to pin one."
                ));
            }
        }
        self.info(format!("Subagent model: {}", choice.label()));
        self.subagent_model = choice;
    }

    fn open_endpoints(&mut self, target: ModelTarget) {
        let model = match target {
            ModelTarget::Main => self.current_model(),
            ModelTarget::Subagent => self.subagent_model_info(),
        };
        let Some(model) = model else {
            return;
        };
        if model.provider != OPENROUTER {
            let which = match target {
                ModelTarget::Main => "an OpenRouter model",
                ModelTarget::Subagent => "an OpenRouter subagent model",
            };
            self.error(format!("/or-model: select {which} first."));
            return;
        }
        let key = model.key();
        self.info(format!("Fetching endpoints for {key}…"));
        self.send(Request::Endpoints { model: key }, Pending::Endpoints);
    }

    fn on_endpoints(&mut self, list: EndpointList) {
        self.endpoint_model = list.model;
        self.endpoints = list.rows;
        self.endpoints
            .sort_by(|a, b| a.cost().total_cmp(&b.cost()));
        if self.endpoints.is_empty() {
            self.error(format!(
                "No tool-capable endpoints for {}.",
                self.endpoint_model
            ));
            return;
        }
        self.endpoint_filter.clear();
        self.endpoint_sel = self
            .pins
            .get(&self.endpoint_model)
            .and_then(|pin| self.endpoints.iter().position(|row| row.tag == pin.tag))
            .unwrap_or(0);
        self.endpoint_view_only = self
            .models
            .iter()
            .find(|m| m.key() == self.endpoint_model)
            .is_some_and(|m| !routable(m));
        self.endpoint_return = self.mode;
        self.keymap.reset();
        self.mode = Mode::Endpoints;
    }

    pub fn endpoint_matches(&self) -> Vec<&EndpointRow> {
        let filter = self.endpoint_filter.to_lowercase();
        self.endpoints
            .iter()
            .filter(|row| {
                let hay = format!("{} {} {}", row.provider, row.quant, row.tag).to_lowercase();
                filter.split_whitespace().all(|term| hay.contains(term))
            })
            .collect()
    }

    fn close_endpoints(&mut self) {
        self.keymap.reset();
        self.mode = self.endpoint_return;
    }

    fn move_endpoint(&mut self, delta: isize) {
        let len = self.endpoint_matches().len() as isize;
        if len > 0 {
            self.endpoint_sel = (self.endpoint_sel as isize + delta).rem_euclid(len) as usize;
        }
    }

    fn pick_endpoint(&mut self) {
        let Some(row) = self
            .endpoint_matches()
            .get(self.endpoint_sel)
            .map(|row| (*row).clone())
        else {
            return;
        };
        let view_only = self.endpoint_view_only;
        let model = self.endpoint_model.clone();
        self.close_endpoints();
        if view_only {
            return;
        }
        let now = now_ms();
        let pin = Pin {
            tag: row.tag.clone(),
            provider: row.provider.clone(),
            quant: row.quant.clone(),
            cost: Some(row.cost()),
            cost_at: Some(now),
            pinned_at: now,
        };
        self.pins.insert(model.clone(), pin.clone());
        self.send(Request::Pin { model: model.clone(), pin }, Pending::Pin);
        self.info(format!("{model} → {} ({})", row.provider, row.quant));
    }

    pub fn pin_label(&self) -> Option<String> {
        let model = self.current_model()?;
        if model.provider != OPENROUTER {
            return None;
        }
        match self.pins.get(&model.key()) {
            Some(pin) => Some(match pin.cost {
                Some(cost) => format!("{} {}", pin.provider, crate::ui::cost(cost)),
                None => pin.provider.clone(),
            }),
            None if routable(model) => Some("unpinned".to_string()),
            None => None,
        }
    }

    fn redraw_chat(&mut self) {
        self.conv.notices.clear();
    }

    fn act(&mut self, action: Action, ev: KeyEvent) {
        self.graph_descend = false;
        if !matches!(
            action,
            Action::CompletionNext | Action::CompletionPrev | Action::AcceptCompletion
        ) {
            self.path_menu = None;
        }
        match action {
            Action::Abort => self.abort(),
            Action::Exit => {
                if self.editor.is_empty() {
                    self.quit = true;
                } else {
                    self.unbound(ev);
                }
            }
            Action::CycleSandbox => self.cycle_sandbox(),
            Action::CycleThinking => self.cycle_thinking(),
            Action::ToggleTools => {
                self.expanded = !self.expanded;
                self.redraw_chat();
            }
            Action::ToggleThinking => {
                self.show_thinking = !self.show_thinking;
                self.redraw_chat();
                self.info(if self.show_thinking {
                    "Thinking blocks: visible"
                } else {
                    "Thinking blocks: hidden"
                });
            }
            Action::ToggleDetail => {
                self.detailed = !self.detailed;
                if !self.detailed
                    && let Some(sel) = &self.tree_sel
                    && let Some(s) = self.cache.nodes.get(sel)
                {
                    self.tree_sel = Some(s.exchange_root_id.clone());
                }
                self.graph_off = (0, 0);
                self.graph_msg = None;
            }
            Action::ToNormal => self.set_mode(Mode::Normal),
            Action::OpenGraph => self.set_mode(Mode::Graph),
            Action::CloseGraph => self.set_mode(Mode::Normal),
            Action::Submit | Action::FollowUp => {
                let kind = if action == Action::FollowUp {
                    QueueKind::FollowUp
                } else {
                    QueueKind::Steer
                };
                self.submit(kind);
                if self.mode == Mode::Normal && self.editor.is_empty() {
                    self.set_mode(Mode::Insert);
                }
            }
            Action::Dequeue => self.dequeue(),
            Action::NewLine => self.editor.insert("\n"),
            Action::YankMessage => {
                if let Some(text) = self.conv.last_message() {
                    self.yank = Some(text);
                    self.info("Yanked message");
                }
            }
            Action::GraphParent => {
                if let Some(sel) = self.tree_sel.clone()
                    && let Some(parent) = self.tree_parent(&sel)
                {
                    self.graph_memory.insert(parent.clone(), sel);
                    self.tree_sel = parent;
                }
            }
            Action::GraphChild => self.graph_child(),
            Action::GraphTop => self.tree_sel = None,
            Action::GraphBottom => {
                self.graph_descend = true;
                self.graph_bottom();
            }
            Action::GraphNext => self.move_spatial(1),
            Action::GraphPrev => self.move_spatial(-1),
            Action::GraphEnter => self.tree_enter(),
            Action::GraphGenNext => self.cycle_generation(1),
            Action::GraphGenPrev => self.cycle_generation(-1),
            Action::StartSearch => {
                self.search_input.clear();
                self.set_mode(Mode::Search);
            }
            Action::RunSearch => {
                let query = self.search_input.trim().to_string();
                self.set_mode(Mode::Graph);
                if !query.is_empty() {
                    self.send(Request::Search { query }, Pending::Search);
                }
            }
            Action::CancelSearch => self.set_mode(Mode::Graph),
            Action::OpenModels => self.open_models(ModelTarget::Main),
            Action::OpenParent => self.open_parent(),
            Action::PickModel => self.pick_model(),
            Action::CancelModels => self.close_models(),
            Action::ModelNext => self.move_model(1),
            Action::ModelPrev => self.move_model(-1),
            Action::EndpointNext => self.move_endpoint(1),
            Action::EndpointPrev => self.move_endpoint(-1),
            Action::PickEndpoint => self.pick_endpoint(),
            Action::CancelEndpoints => self.close_endpoints(),
            Action::CommandNext => self.move_command(1),
            Action::CommandPrev => self.move_command(-1),
            Action::CompleteCommand => self.complete_command(),
            Action::CompletePath => self.complete_path(ev),
            Action::CompletionNext => self.move_completion(1),
            Action::CompletionPrev => self.move_completion(-1),
            Action::AcceptCompletion => self.accept_completion(),
            Action::CancelCompletion => {}
            Action::RunCommand => {
                self.complete_command();
                self.submit(QueueKind::Steer);
            }
            Action::SearchNext => {
                if !self.hits.is_empty() {
                    self.hit_idx = (self.hit_idx + 1) % self.hits.len();
                    self.jump_to_hit();
                }
            }
            Action::SearchPrev => {
                if !self.hits.is_empty() {
                    self.hit_idx = (self.hit_idx + self.hits.len() - 1) % self.hits.len();
                    self.jump_to_hit();
                }
            }
        }
    }

    fn jump_to_hit(&mut self) {
        let Some(hit) = self.hits.get(self.hit_idx) else {
            return;
        };
        let target = if self.detailed {
            hit.id.clone()
        } else {
            hit.exchange_root_id.clone()
        };
        let msg = format!("Match {}/{}: {}", self.hit_idx + 1, self.hits.len(), hit.label);
        self.tree_sel = Some(target);
        self.info(msg);
    }

    fn cycle_generation(&mut self, delta: isize) {
        let mut gens: Vec<&Generation> = self.gens.values().collect();
        gens.sort_by(|a, b| (a.started_at, &a.id).cmp(&(b.started_at, &b.id)));
        let targets: Vec<(NodeId, NodeId)> = gens
            .iter()
            .map(|g| {
                let target = if self.detailed { g.leaf_node_id.clone() } else { g.root_user_id.clone() };
                (target, g.root_user_id.clone())
            })
            .collect();
        if targets.is_empty() {
            self.info("No running generations");
            return;
        }
        let n = targets.len();
        let idx = match targets.iter().position(|(t, _)| self.tree_sel.as_ref() == Some(t)) {
            Some(i) => (i as isize + delta).rem_euclid(n as isize) as usize,
            None if delta < 0 => n - 1,
            None => 0,
        };
        let (target, root) = targets[idx].clone();
        let label = self
            .cache
            .nodes
            .get(&root)
            .map(|s| s.label.lines().next().unwrap_or("").to_string())
            .unwrap_or_else(|| "…".to_string());
        self.tree_sel = Some(target);
        self.info(format!("Generation {}/{n}: {label}", idx + 1));
    }

    pub fn move_sibling(&mut self, delta: isize) {
        let Some(sel) = self.tree_sel.clone() else {
            return;
        };
        let Some(siblings) = self.tree_siblings(&sel) else {
            return;
        };
        let Some(pos) = siblings.iter().position(|s| *s == sel) else {
            return;
        };
        let next = pos as isize + delta;
        if next >= 0
            && let Some(id) = siblings.get(next as usize)
        {
            self.tree_sel = Some(id.clone());
        }
    }

    fn tree_enter(&mut self) {
        let Some(sel) = self.tree_sel.clone() else {
            self.new_conversation();
            return;
        };
        let summary = self.cache.nodes.get(&sel).cloned();
        let subagent = summary.as_ref().is_some_and(|s| {
            let root = if s.exchange_root_id == s.id {
                Some(s)
            } else {
                self.cache.nodes.get(&s.exchange_root_id)
            };
            root.is_some_and(|r| r.spawned_by.is_some())
        });
        let subagent_root = subagent && summary.as_ref().is_some_and(|s| s.kind == NodeKind::User);

        if !self.detailed || subagent_root {
            let Some(ex) = self.exchange(&sel) else {
                self.info("Loading…");
                return;
            };
            let last = ex.chain.last().cloned().unwrap_or(sel.clone());
            let running = self.cache.nodes.get(&last).is_some_and(|s| s.status.is_running())
                || self.gens.values().any(|g| g.root_user_id == sel);
            let target = if running {
                self.gens
                    .values()
                    .find(|g| g.root_user_id == sel)
                    .map(|g| g.leaf_node_id.clone())
                    .unwrap_or(last)
            } else {
                last
            };
            self.remember_return(subagent);
            self.set_cursor(Some(target), running);
            self.set_mode(Mode::Normal);
            return;
        }

        let Some(s) = summary else {
            return;
        };
        self.remember_return(subagent);
        if s.kind == NodeKind::User {
            self.set_cursor(s.parent_id.clone(), false);
            self.editor.take();
            self.send(Request::Node { id: sel }, Pending::EditResend);
            self.set_mode(Mode::Insert);
        } else {
            self.set_cursor(Some(sel), s.status.is_running());
            self.set_mode(Mode::Normal);
        }
    }

    fn remember_return(&mut self, subagent: bool) {
        if !subagent {
            self.back.clear();
        } else if self.conv.spawned_by().is_none() {
            self.push_back();
        }
    }

    fn sync_tasks(&mut self) {
        let mut missing = HashSet::new();
        for call in self.conv.task_calls() {
            let key = (call.turn_id.clone(), call.call_id.clone());
            match call.subagent {
                Some(root) => {
                    self.task_roots.insert(key, root);
                }
                None if call.pending && !self.task_roots.contains_key(&key) => {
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
        if let Some(progress) = self.progress.get_mut(&summary.exchange_root_id) {
            progress.note(summary);
        }
    }

    fn track_subagent(&mut self, root: &NodeId) {
        if self.progress.contains_key(root) {
            return;
        }
        self.progress.insert(root.clone(), Progress::default());
        self.cache.invalidate(CacheKey::Exchange(root.clone()));
        self.exchange(root);
    }

    pub fn task_progress(&mut self) -> Tasks {
        let mut tasks = Tasks::new();
        for call in self.conv.task_calls().into_iter().filter(|c| c.pending) {
            let key = (call.turn_id, call.call_id);
            let Some(root) = self.task_roots.get(&key).cloned() else {
                continue;
            };
            let Some(progress) = self.progress.get(&root) else {
                self.track_subagent(&root);
                continue;
            };
            let activity = match progress.last.as_ref().map(activity) {
                Some(current) if !current.is_empty() => current,
                _ if !progress.activity.is_empty() => progress.activity.clone(),
                Some(_) if progress.last.as_ref().is_some_and(|s| s.kind == NodeKind::Turn) => {
                    "thinking".to_string()
                }
                _ => String::new(),
            };
            tasks.insert(
                key,
                TaskProgress {
                    activity,
                },
            );
        }
        tasks
    }

    fn push_back(&mut self) {
        let generation = match self.conv.spawned_by() {
            Some(_) => None,
            None => self.viewed_generation(),
        };
        self.back.push(Back {
            cursor: self.cursor.clone(),
            follow: self.follow,
            generation,
        });
    }

    fn open_parent(&mut self) {
        let Some(spawn) = self.conv.spawned_by().cloned() else {
            self.error("Not viewing a subagent");
            return;
        };
        let (cursor, follow) = match self.back.pop() {
            Some(Back {
                generation: Some(generation),
                cursor,
                ..
            }) => match self.gens.get(&generation) {
                Some(g) => (Some(g.leaf_node_id.clone()), true),
                None => (
                    self.finished_leaf.get(&generation).cloned().or(cursor),
                    false,
                ),
            },
            Some(back) => (back.cursor, back.follow),
            None => {
                let running = self.gens.values().any(|g| g.leaf_node_id == spawn.turn_id);
                (Some(spawn.turn_id), running)
            }
        };
        self.set_cursor(cursor, follow);
        self.set_mode(Mode::Normal);
    }

    fn new_conversation(&mut self) {
        self.set_cursor(None, false);
        self.set_mode(Mode::Insert);
        self.info("New conversation");
    }

    fn command_query(&self) -> Option<String> {
        if self.mode != Mode::Insert {
            return None;
        }
        let query = self.editor.before_cursor().strip_prefix('/')?.to_string();
        (!query.contains(char::is_whitespace)).then_some(query)
    }

    pub fn command_menu(&self) -> Option<CommandMenu> {
        let query = self.command_query()?;
        let matches = commands::matching(&query);
        if matches.is_empty() {
            return None;
        }
        let selected = match &self.command_sel {
            Some((q, i)) if *q == query => (*i).min(matches.len() - 1),
            _ => 0,
        };
        Some(CommandMenu { matches, selected })
    }

    fn move_command(&mut self, delta: isize) {
        let (Some(query), Some(menu)) = (self.command_query(), self.command_menu()) else {
            return;
        };
        let len = menu.matches.len() as isize;
        let selected = (menu.selected as isize + delta).rem_euclid(len) as usize;
        self.command_sel = Some((query, selected));
    }

    fn complete_command(&mut self) {
        let Some(menu) = self.command_menu() else {
            return;
        };
        let name = menu.matches[menu.selected].name;
        self.editor.replace_before_cursor(&format!("/{name} "));
    }

    fn complete_path(&mut self, ev: KeyEvent) {
        let bash = self.editor.text().trim_start().starts_with('!');
        let before: Vec<char> = self.editor.before_cursor().chars().collect();
        let Some(word) = complete::word(&before, bash) else {
            self.unbound(ev);
            return;
        };
        let Some(sandbox) = self.selected_sandbox().map(|s| s.id.clone()) else {
            return;
        };
        let prefix = word.prefix.clone();
        let pending = Pending::Complete {
            word,
            text: self.editor.text(),
            cursor: self.editor.cursor(),
        };
        self.send(Request::Complete { sandbox, prefix }, pending);
    }

    fn on_completions(&mut self, word: Word, text: String, cursor: usize, items: Vec<Completion>) {
        if self.mode != Mode::Insert || self.editor.text() != text || self.editor.cursor() != cursor {
            return;
        }
        match items.as_slice() {
            [] => {}
            [item] => {
                let item = item.clone();
                self.editor
                    .replace_from(word.start, &complete::render(&item.value, &word, !item.dir));
            }
            _ => {
                let common = complete::common_prefix(&items);
                if common.chars().count() > word.prefix.chars().count()
                    && common.starts_with(&word.prefix)
                {
                    self.editor
                        .replace_from(word.start, &complete::render(&common, &word, false));
                }
                self.path_menu = Some(PathMenu {
                    word,
                    text: self.editor.text(),
                    cursor: self.editor.cursor(),
                    items,
                    selected: 0,
                });
            }
        }
    }

    pub fn path_menu(&self) -> Option<&PathMenu> {
        self.path_menu.as_ref().filter(|m| {
            self.mode == Mode::Insert
                && self.editor.cursor() == m.cursor
                && self.editor.text() == m.text
        })
    }

    fn move_completion(&mut self, delta: isize) {
        if let Some(menu) = &mut self.path_menu {
            let len = menu.items.len() as isize;
            menu.selected = (menu.selected as isize + delta).rem_euclid(len) as usize;
        }
    }

    fn accept_completion(&mut self) {
        if self.path_menu().is_none() {
            return;
        }
        let Some(menu) = self.path_menu.take() else {
            return;
        };
        let item = &menu.items[menu.selected];
        self.editor
            .replace_from(menu.word.start, &complete::render(&item.value, &menu.word, !item.dir));
    }

    fn command(&mut self, input: &str) {
        if let Some(question) = input
            .strip_prefix("btw")
            .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
        {
            self.btw(question.trim());
            return;
        }
        if let Some(objective) = input
            .strip_prefix("goal")
            .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
        {
            let objective = objective.trim();
            let objective = match objective.is_empty() {
                true => self.default_goal.clone(),
                false => Some(objective.to_string()),
            };
            match objective {
                Some(objective) => self.start_goal(Some(objective)),
                None => self.error("Usage: /goal <objective>"),
            }
            return;
        }
        let mut parts = input.split_whitespace();
        let name = parts.next().unwrap_or("");
        let args: Vec<&str> = parts.collect();
        match name {
            "new" if args.is_empty() => {
                self.editor.take();
                self.new_conversation();
            }
            "new" => self.error("/new takes no arguments"),
            "or-model" if args.is_empty() => self.open_endpoints(ModelTarget::Main),
            "or-model" if args == ["subagent"] => self.open_endpoints(ModelTarget::Subagent),
            "or-model" => self.error("/or-model takes no arguments, or 'subagent'"),
            "daybreak" => self.set_daybreak(&args),
            "clear" if args.is_empty() => self.toggle_clear(),
            "clear" => self.error("/clear takes no arguments"),
            "goal-resume" if args.is_empty() => self.start_goal(None),
            "goal-resume" => self.error("/goal-resume takes no arguments"),
            "goal-limit" => self.set_goal_limit(&args),
            "goal-lock" if args.is_empty() => {
                self.editor.take();
                self.send(Request::GoalLock, Pending::Goal);
            }
            "goal-lock" => self.error("/goal-lock takes no arguments"),
            "goal-last-lap" => self.goal_last_lap(&args),
            "subagent-model" | "parent" => {
                self.editor.take();
                self.subagent_command(name, &args);
            }
            _ => self.error(format!("Unknown command: /{name}")),
        }
    }

    fn subagent_command(&mut self, name: &str, args: &[&str]) {
        match name {
            "subagent-model" => match args {
                [] => self.open_models(ModelTarget::Subagent),
                [key] => self.set_subagent_model(SubagentModel::parse(key)),
                _ => self.error("/subagent-model takes at most one argument: inherit or <provider>/<id>"),
            },
            _ if args.is_empty() => self.open_parent(),
            _ => self.error("/parent takes no arguments"),
        }
    }

    fn stable_node(&self) -> Option<NodeId> {
        self.conv
            .nodes
            .iter()
            .rev()
            .find(|n| !n.status.is_running())
            .map(|n| n.id.clone())
    }

    fn btw(&mut self, question: &str) {
        if question.is_empty() {
            self.error("Usage: /btw <question>");
            return;
        }
        if self.conv.spawned_by().is_some() {
            self.error("Subagent conversations are read-only; press ctrl+g or run /parent to return");
            return;
        }
        if !self.conv.is_loaded_for(&self.cursor) {
            self.error("Conversation is still loading");
            return;
        }
        let question = question.to_string();
        let parent = self.stable_node();
        if self.submit_to(parent, question, false) {
            self.editor.take();
        }
    }

    fn submit(&mut self, kind: QueueKind) {
        let input = self.editor.text();
        if input.trim().is_empty() {
            return;
        }
        if let Some(rest) = input.strip_prefix('/') {
            self.command(rest);
            return;
        }
        if self.conv.spawned_by().is_some() {
            self.error("Subagent conversations are read-only; press ctrl+g or run /parent to return");
            return;
        }
        if let Some(generation) = self.viewed_generation() {
            let text = self.editor.take();
            let request = Request::Queue {
                generation,
                kind,
                text: unescape_command(&text).to_string(),
            };
            self.send(request, Pending::Queue(text));
            return;
        }
        if let Some(last) = self.conv.nodes.last()
            && self.cursor.as_ref() == Some(&last.id)
            && last.status.is_running()
        {
            self.error("Cannot submit under a node that is still generating");
            return;
        }
        if !self.conv.is_loaded_for(&self.cursor) {
            self.error("Conversation is still loading");
            return;
        }
        let text = self.editor.text();
        let reset = self.clear_next;
        if self.submit_to(self.cursor.clone(), text, reset) {
            self.clear_next = false;
            self.editor.take();
        }
    }

    fn ready_sandbox(&mut self) -> Option<SandboxInfo> {
        let Some(sandbox) = self.selected_sandbox().cloned() else {
            self.error("No sandbox available");
            return None;
        };
        match (sandbox.state, sandbox.mode) {
            (SandboxState::Ready, _) => Some(sandbox),
            (SandboxState::Gone, SandboxMode::Session) => {
                self.error("Sandbox gone");
                None
            }
            _ => {
                self.error("Sandbox starting");
                None
            }
        }
    }

    pub fn goal_label(&self) -> Option<String> {
        let goal = self.goal.as_ref()?;
        let state = if goal.retrying {
            Some("retrying".to_string())
        } else if goal.handover {
            Some("handover".to_string())
        } else if goal.last_lap {
            Some("last lap".to_string())
        } else {
            None
        };
        let locked = goal.locked.then(|| "locked".to_string());
        let parts = [state, locked].into_iter().flatten().collect::<Vec<_>>();
        Some(match parts.is_empty() {
            true => "goal".to_string(),
            false => format!("goal ({})", parts.join(", ")),
        })
    }

    fn toggle_clear(&mut self) {
        if self.busy() {
            self.error("Cannot clear the context while generating");
            return;
        }
        self.editor.take();
        self.clear_next = !self.clear_next;
        self.info(match self.clear_next {
            true => "The context will be cleared for the next message",
            false => "Context clear cancelled",
        });
    }

    fn start_goal(&mut self, objective: Option<String>) {
        if self.conv.spawned_by().is_some() {
            self.error("Subagent conversations are read-only; press ctrl+g or run /parent to return");
            return;
        }
        if !self.conv.is_loaded_for(&self.cursor) {
            self.error("Conversation is still loading");
            return;
        }
        let generation = self.viewed_generation();
        if generation.is_none()
            && let Some(last) = self.conv.nodes.last()
            && self.cursor.as_ref() == Some(&last.id)
            && last.status.is_running()
        {
            self.error("Cannot start a goal under a node that is still generating");
            return;
        }
        let Some(sandbox) = self.ready_sandbox() else {
            return;
        };
        self.editor.take();
        let request = Request::GoalStart {
            objective,
            parent: self.cursor.clone(),
            generation,
            sandbox: sandbox.id,
            model: self.model.clone(),
            thinking: self.effective_thinking(),
            daybreak: self.daybreak,
            subagent_model: self.subagent_model.clone(),
            limit: self.goal_limit,
        };
        self.send(request, Pending::Goal);
    }

    fn set_goal_limit(&mut self, args: &[&str]) {
        let value = args.join("");
        match value.as_str() {
            "" => {
                self.editor.take();
                let text = match self.goal_limit {
                    Some(limit) => format!("Goal limit: {limit}%"),
                    None => "Goal limit: off".to_string(),
                };
                self.info(text);
            }
            "now" => {
                if self.goal.is_none() {
                    self.error("No active goal.");
                    return;
                }
                self.editor.take();
                self.send(Request::GoalHandover, Pending::Goal);
            }
            "off" => {
                self.editor.take();
                self.goal_limit = None;
                self.info("Goal limit disabled.");
                if self.goal.is_some() {
                    self.send(Request::GoalLimit { limit: None }, Pending::Goal);
                }
            }
            value => {
                let percent = value
                    .strip_suffix('%')
                    .unwrap_or(value)
                    .parse::<f64>()
                    .ok()
                    .filter(|p| *p > 0.0 && *p <= 100.0);
                let Some(percent) = percent else {
                    self.error("Usage: /goal-limit <percent>% | off | now");
                    return;
                };
                self.editor.take();
                self.goal_limit = Some(percent);
                self.info(format!("Goal limit set to {percent}%"));
                if self.goal.is_some() {
                    self.send(Request::GoalLimit { limit: Some(percent) }, Pending::Goal);
                }
            }
        }
    }

    fn goal_last_lap(&mut self, args: &[&str]) {
        let value = match args {
            [] => None,
            ["on"] => Some(true),
            ["off"] => Some(false),
            _ => {
                self.error("Usage: /goal-last-lap [on|off]");
                return;
            }
        };
        if self.goal.is_none() {
            self.error("No active goal.");
            return;
        }
        self.editor.take();
        self.send(Request::GoalLastLap { value }, Pending::Goal);
    }

    fn submit_to(&mut self, parent: Option<NodeId>, text: String, reset: bool) -> bool {
        let Some(sandbox) = self.ready_sandbox() else {
            return false;
        };
        let conn = self.conn.clone();
        let local = self.local.clone();
        let model = self.model.clone();
        let thinking = self.effective_thinking();
        let daybreak = self.daybreak;
        let subagent_model = self.subagent_model.clone();
        tokio::spawn(async move {
            let request = Request::Submit {
                parent,
                text: unescape_command(&text).to_string(),
                sandbox: sandbox.id,
                model,
                thinking,
                daybreak,
                subagent_model,
                reset,
            };
            let result = match conn.request(request).await {
                Ok(Response::Submitted(submitted)) => Ok(submitted),
                Ok(other) => Err(format!("Unexpected response from server: {other:?}")),
                Err(e) => Err(e),
            };
            let _ = local.send(Local::Submitted {
                text,
                reset,
                result,
            });
        });
        true
    }
}

fn unescape_command(text: &str) -> &str {
    text.strip_prefix(' ')
        .filter(|t| t.starts_with('/'))
        .unwrap_or(text)
}
