use std::time::{Duration, Instant};

use rai_protocol::{GoalPhase, QueueKind, Request};
use ratatui::crossterm::event::{KeyCode, KeyEvent};

use super::{App, ModelTarget, Pending, Screen};
use crate::{
    editor::ViMode,
    graph::GraphSel,
    keymap::{Action, Context, Hint, Out},
};

const DOUBLE_PRESS: Duration = Duration::from_millis(500);

impl App {
    fn context(&self) -> Context {
        match &self.screen {
            Screen::Prompt => match self.editor.mode() {
                ViMode::Insert if self.path_menu().is_some() => Context::Completions,
                ViMode::Insert if self.command_menu().is_some() => Context::Commands,
                ViMode::Insert => Context::Insert,
                ViMode::Normal => Context::Normal,
                ViMode::Visual | ViMode::VLine => Context::Visual,
            },
            Screen::Graph => Context::Graph,
            Screen::Search => Context::Search,
            Screen::Models(_) | Screen::Endpoints(_) | Screen::SubagentStatus(_) => Context::Picker,
        }
    }

    /// Legend entries for the current screen; empty where none is shown.
    pub fn key_hints(&self) -> &[Hint] {
        self.keymap.hints(self.context())
    }

    pub fn on_key(&mut self, ev: KeyEvent) {
        if self.vi_mode().is_some_and(|m| m != ViMode::Insert)
            && self.editor.has_pending()
            && !self.keymap.has_pending()
        {
            self.editor.normal_key(ev);
            return;
        }
        let context = self.context();
        for out in self.keymap.feed(context, ev) {
            match out {
                Out::Action(action) => self.act(action, ev),
                Out::Key(key) => {
                    self.menus.path = None;
                    self.unbound(key);
                }
            }
        }
    }

    pub fn on_paste(&mut self, text: String) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        match self.screen {
            Screen::Prompt if self.editor.mode() == ViMode::Insert => {
                self.menus.path = None;
                self.editor.insert(&text);
            }
            Screen::Search => self.graph.search.push_str(&text.replace('\n', " ")),
            Screen::Models(_) | Screen::Endpoints(_) | Screen::SubagentStatus(_) => {
                if let Some(p) = self.picker_mut() {
                    p.edit(|f| f.push_str(&text.replace('\n', " ")));
                }
            }
            _ => {}
        }
    }

    fn unbound(&mut self, ev: KeyEvent) {
        match self.screen {
            Screen::Prompt if self.editor.mode() == ViMode::Insert => {
                self.editor.insert_key(ev);
            }
            Screen::Prompt => self.editor.normal_key(ev),
            Screen::Search => match ev.code {
                KeyCode::Char(c) => self.graph.search.push(c),
                KeyCode::Backspace => {
                    self.graph.search.pop();
                }
                _ => {}
            },
            Screen::Models(_) | Screen::Endpoints(_) | Screen::SubagentStatus(_) => {
                if let Some(p) = self.picker_mut() {
                    match ev.code {
                        KeyCode::Char(c) => p.edit(|f| f.push(c)),
                        KeyCode::Backspace => p.edit(|f| {
                            f.pop();
                        }),
                        _ => {}
                    }
                }
            }
            Screen::Graph => {}
        }
    }

    fn show(&mut self, screen: Screen) {
        self.keymap.reset();
        self.graph.descend = false;
        if matches!(screen, Screen::Graph) && !matches!(self.screen, Screen::Search) {
            self.graph.detailed = false;
            let sel = self.cursor_tree_item().map_or(GraphSel::Root, GraphSel::Node);
            self.graph.reset(sel);
        }
        self.screen = screen;
    }

    pub(super) fn to_insert(&mut self) {
        self.show(Screen::Prompt);
        if self.editor.mode() != ViMode::Insert {
            self.editor.enter_insert();
        }
    }

    pub(super) fn to_normal(&mut self) {
        self.show(Screen::Prompt);
        self.editor.escape();
    }

    fn abort(&mut self) {
        if self.picker_mut().is_some() {
            self.close_picker();
            return;
        }
        if self.abort_viewed() {
            self.last_ctrl_c = None;
            return;
        }
        if self.server.goal.as_ref().is_some_and(|g| g.phase == GoalPhase::Retrying) {
            self.last_ctrl_c = None;
            self.send(Request::GoalCancel, Pending::Goal);
            return;
        }
        let now = Instant::now();
        if self
            .last_ctrl_c
            .is_some_and(|t| now.duration_since(t) < DOUBLE_PRESS)
        {
            self.quit = true;
            return;
        }
        self.last_ctrl_c = Some(now);
        match self.screen {
            Screen::Prompt => {
                self.editor.clear();
                self.to_insert();
            }
            Screen::Search => self.show(Screen::Graph),
            _ => {}
        }
    }

    fn act(&mut self, action: Action, ev: KeyEvent) {
        self.graph.descend = false;
        if !matches!(
            action,
            Action::CompletionNext | Action::CompletionPrev | Action::AcceptCompletion
        ) {
            self.menus.path = None;
        }
        match action {
            Action::Abort => self.abort(),
            Action::CycleSandbox => self.cycle_sandbox(),
            Action::CycleThinking => self.cycle_thinking(),
            Action::ToggleTools => {
                self.chat.expanded = !self.chat.expanded;
                self.chat.conv.clear_notices();
            }
            Action::ToggleThinking => {
                self.chat.show_thinking = !self.chat.show_thinking;
                self.chat.conv.clear_notices();
                self.info(match self.chat.show_thinking {
                    true => "Thinking blocks: visible",
                    false => "Thinking blocks: hidden",
                });
            }
            Action::ToggleDetail => self.toggle_detail(),
            Action::ToNormal | Action::CloseGraph => self.to_normal(),
            Action::OpenGraph => self.show(Screen::Graph),
            Action::Submit | Action::FollowUp => {
                let kind = match action {
                    Action::FollowUp => QueueKind::FollowUp,
                    _ => QueueKind::Steer,
                };
                self.submit(kind);
                if self.vi_mode() == Some(ViMode::Normal) && self.editor.is_empty() {
                    self.to_insert();
                }
            }
            Action::Dequeue => self.dequeue(),
            Action::NewLine => self.editor.insert("\n"),
            Action::YankMessage => {
                if let Some(text) = self.chat.conv.last_message() {
                    self.yank = Some(text);
                    self.info("Yanked message");
                }
            }
            Action::GraphParent => self.graph_up(),
            Action::GraphChild => self.graph_child(),
            Action::GraphTop => self.graph.sel = GraphSel::Root,
            Action::GraphBottom => {
                self.graph.descend = true;
                self.graph_bottom();
            }
            Action::GraphNext => self.move_spatial(1),
            Action::GraphPrev => self.move_spatial(-1),
            Action::GraphFirst => self.move_sibling_edge(false),
            Action::GraphLast => self.move_sibling_edge(true),
            Action::GraphEnter => self.tree_enter(),
            Action::GraphGenNext => self.cycle_generation(1),
            Action::GraphGenPrev => self.cycle_generation(-1),
            Action::StartSearch => {
                self.graph.search.clear();
                self.show(Screen::Search);
            }
            Action::RunSearch => {
                let query = self.graph.search.trim().to_string();
                self.show(Screen::Graph);
                if !query.is_empty() {
                    self.send(Request::Search { query }, Pending::Search);
                }
            }
            Action::CancelSearch => self.show(Screen::Graph),
            Action::SearchNext => self.step_hit(1),
            Action::SearchPrev => self.step_hit(-1),
            Action::OpenModels => self.open_models(ModelTarget::Main),
            Action::OpenParent => self.open_parent(),
            Action::Pick => self.pick(),
            Action::CancelPicker => self.close_picker(),
            Action::PickerNext => self.move_picker(1),
            Action::PickerPrev => self.move_picker(-1),
            Action::CommandNext => self.move_command(1),
            Action::CommandPrev => self.move_command(-1),
            Action::CompleteCommand => self.complete_command(),
            Action::RunCommand => {
                self.complete_command();
                self.submit(QueueKind::Steer);
            }
            Action::CompletePath => self.complete_path(ev),
            Action::CompletionNext => self.move_completion(1),
            Action::CompletionPrev => self.move_completion(-1),
            Action::AcceptCompletion => self.accept_completion(),
            Action::CancelCompletion => self.menus.path = None,
        }
    }
}
