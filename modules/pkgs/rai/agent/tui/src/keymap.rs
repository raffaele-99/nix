use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Insert,
    Commands,
    Completions,
    Normal,
    Visual,
    Graph,
    Search,
    Models,
    Endpoints,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Abort,
    Exit,
    ToggleTools,
    ToggleThinking,
    ToggleDetail,
    ToNormal,
    OpenGraph,
    CloseGraph,
    Submit,
    FollowUp,
    Dequeue,
    NewLine,
    YankMessage,
    CycleSandbox,
    CycleThinking,
    GraphParent,
    GraphChild,
    GraphNext,
    GraphPrev,
    GraphTop,
    GraphBottom,
    GraphEnter,
    GraphGenNext,
    GraphGenPrev,
    StartSearch,
    SearchNext,
    SearchPrev,
    RunSearch,
    CancelSearch,
    OpenModels,
    OpenParent,
    PickModel,
    CancelModels,
    ModelNext,
    ModelPrev,
    EndpointNext,
    EndpointPrev,
    PickEndpoint,
    CancelEndpoints,
    CommandNext,
    CommandPrev,
    CompleteCommand,
    RunCommand,
    CompletePath,
    CompletionNext,
    CompletionPrev,
    AcceptCompletion,
    CancelCompletion,
}

use Action::*;
use Mode::*;

const ALL: &[Mode] = &[
    Insert, Commands, Completions, Normal, Visual, Graph, Search, Models, Endpoints,
];
const PROMPT: &[Mode] = &[Insert, Commands, Completions, Normal, Visual];
const INSERT: &[Mode] = &[Insert, Commands, Completions];

const BINDINGS: &[(&[Mode], &str, Action)] = &[
    (&[Completions], "<Down>", CompletionNext),
    (&[Completions], "<C-n>", CompletionNext),
    (&[Completions], "<Up>", CompletionPrev),
    (&[Completions], "<C-p>", CompletionPrev),
    (&[Completions], "<Tab>", AcceptCompletion),
    (&[Completions], "<CR>", AcceptCompletion),
    (&[Completions], "<Esc>", CancelCompletion),
    (&[Commands], "<Down>", CommandNext),
    (&[Commands], "<C-n>", CommandNext),
    (&[Commands], "<Up>", CommandPrev),
    (&[Commands], "<C-p>", CommandPrev),
    (&[Commands], "<Tab>", CompleteCommand),
    (&[Commands], "<CR>", RunCommand),
    (&[Insert], "<Tab>", CompletePath),
    (ALL, "<C-c>", Abort),
    (PROMPT, "<C-d>", Exit),
    (PROMPT, "<C-o>", ToggleTools),
    (PROMPT, "<C-t>", ToggleThinking),
    (PROMPT, "<C-x>", YankMessage),
    (PROMPT, "<C-b>", CycleSandbox),
    (PROMPT, "<BackTab>", CycleThinking),
    (PROMPT, "<C-l>", OpenModels),
    (PROMPT, "<C-g>", OpenParent),
    (INSERT, "<Esc>", ToNormal),
    (INSERT, "<CR>", Submit),
    (INSERT, "<A-CR>", FollowUp),
    (PROMPT, "<A-Up>", Dequeue),
    (INSERT, "<S-CR>", NewLine),
    (INSERT, "<C-j>", NewLine),
    (&[Normal], "  ", OpenGraph),
    (&[Normal], "<CR>", Submit),
    (&[Normal], "<A-CR>", FollowUp),
    (&[Graph], "<Esc>", CloseGraph),
    (&[Graph], "q", CloseGraph),
    (&[Graph], "<C-o>", ToggleDetail),
    (&[Graph], "<Left>", GraphPrev),
    (&[Graph], "<Right>", GraphNext),
    (&[Graph], "<Down>", GraphChild),
    (&[Graph], "<Up>", GraphParent),
    (&[Graph], "gg", GraphTop),
    (&[Graph], "G", GraphBottom),
    (&[Graph], "<CR>", GraphEnter),
    (&[Graph], "<C-n>", GraphGenNext),
    (&[Graph], "<C-p>", GraphGenPrev),
    (&[Graph], "/", StartSearch),
    (&[Graph], "n", SearchNext),
    (&[Graph], "N", SearchPrev),
    (&[Search], "<Esc>", CancelSearch),
    (&[Search], "<CR>", RunSearch),
    (&[Models], "<Esc>", CancelModels),
    (&[Models], "<CR>", PickModel),
    (&[Models], "<Down>", ModelNext),
    (&[Models], "<C-n>", ModelNext),
    (&[Models], "<Up>", ModelPrev),
    (&[Models], "<C-p>", ModelPrev),
    (&[Endpoints], "<Esc>", CancelEndpoints),
    (&[Endpoints], "<CR>", PickEndpoint),
    (&[Endpoints], "<Down>", EndpointNext),
    (&[Endpoints], "<C-n>", EndpointNext),
    (&[Endpoints], "<Up>", EndpointPrev),
    (&[Endpoints], "<C-p>", EndpointPrev),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    code: KeyCode,
    mods: KeyModifiers,
}

impl Key {
    pub fn from_event(ev: KeyEvent) -> Key {
        let mut mods = ev.modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT);
        let code = match ev.code {
            KeyCode::Char(c) => {
                mods.remove(KeyModifiers::SHIFT);
                KeyCode::Char(if mods.contains(KeyModifiers::CONTROL) {
                    c.to_ascii_lowercase()
                } else {
                    c
                })
            }
            KeyCode::BackTab => {
                mods.remove(KeyModifiers::SHIFT);
                KeyCode::BackTab
            }
            other => other,
        };
        Key { code, mods }
    }
}

fn parse(seq: &str) -> Vec<Key> {
    let mut keys = vec![];
    let mut rest = seq;
    while !rest.is_empty() {
        if rest.starts_with('<')
            && let Some(end) = rest.find('>')
        {
            let token = &rest[1..end];
            rest = &rest[end + 1..];
            let mut mods = KeyModifiers::NONE;
            let mut name = token;
            loop {
                if let Some(r) = name.strip_prefix("C-") {
                    mods |= KeyModifiers::CONTROL;
                    name = r;
                } else if let Some(r) = name.strip_prefix("A-") {
                    mods |= KeyModifiers::ALT;
                    name = r;
                } else if let Some(r) = name.strip_prefix("S-") {
                    mods |= KeyModifiers::SHIFT;
                    name = r;
                } else {
                    break;
                }
            }
            let code = match name {
                "CR" => KeyCode::Enter,
                "Esc" => KeyCode::Esc,
                "Up" => KeyCode::Up,
                "Down" => KeyCode::Down,
                "Left" => KeyCode::Left,
                "Right" => KeyCode::Right,
                "PageUp" => KeyCode::PageUp,
                "PageDown" => KeyCode::PageDown,
                "Tab" => KeyCode::Tab,
                "BackTab" => KeyCode::BackTab,
                "BS" => KeyCode::Backspace,
                other => KeyCode::Char(other.chars().next().expect("empty key name")),
            };
            keys.push(Key { code, mods });
        } else {
            let c = rest.chars().next().unwrap();
            rest = &rest[c.len_utf8()..];
            keys.push(Key {
                code: KeyCode::Char(c),
                mods: KeyModifiers::NONE,
            });
        }
    }
    keys
}

pub enum Out {
    Action(Action),
    Key(KeyEvent),
}

pub struct Keymap {
    bindings: Vec<(Vec<Mode>, Vec<Key>, Action)>,
    pending: Vec<KeyEvent>,
}

impl Keymap {
    pub fn new() -> Keymap {
        Keymap {
            bindings: BINDINGS
                .iter()
                .map(|(modes, seq, action)| (modes.to_vec(), parse(seq), *action))
                .collect(),
            pending: vec![],
        }
    }

    pub fn reset(&mut self) {
        self.pending.clear();
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn feed(&mut self, mode: Mode, ev: KeyEvent) -> Vec<Out> {
        self.pending.push(ev);
        let keys: Vec<Key> = self.pending.iter().map(|e| Key::from_event(*e)).collect();

        let mut prefix = false;
        for (modes, seq, action) in &self.bindings {
            if !modes.contains(&mode) {
                continue;
            }
            if *seq == keys {
                self.pending.clear();
                return vec![Out::Action(*action)];
            }
            if seq.starts_with(&keys) {
                prefix = true;
            }
        }
        if prefix {
            return vec![];
        }

        let mut events = std::mem::take(&mut self.pending);
        let last = events.pop().expect("pending key");
        if events.is_empty() {
            return vec![Out::Key(last)];
        }
        let mut out: Vec<Out> = events.into_iter().map(Out::Key).collect();
        out.extend(self.feed(mode, last));
        out
    }
}
