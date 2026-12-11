use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Context {
    Insert,
    Commands,
    Completions,
    Normal,
    Visual,
    Graph,
    Search,
    Picker,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Abort,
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
    GraphFirst,
    GraphLast,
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
    Pick,
    CancelPicker,
    PickerNext,
    PickerPrev,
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
use Context::*;

const ALL: &[Context] = &[
    Insert, Commands, Completions, Normal, Visual, Graph, Search, Picker,
];
const PROMPT: &[Context] = &[Insert, Commands, Completions, Normal, Visual];
const INSERT: &[Context] = &[Insert, Commands, Completions];

const BINDINGS: &[(&[Context], &str, Action)] = &[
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
    (&[Picker], "<Esc>", CancelPicker),
    (&[Picker], "<CR>", Pick),
    (&[Picker], "<Down>", PickerNext),
    (&[Picker], "<C-n>", PickerNext),
    (&[Picker], "<Up>", PickerPrev),
    (&[Picker], "<C-p>", PickerPrev),
];

// Graph and search keys also drive the on-screen legend, so each entry lists
// every key bound to the action along with the label shown for it.
type Hinted = (&'static [&'static str], Action, &'static str);

const GRAPH_BINDINGS: &[Hinted] = &[
    (&["<Left>"], GraphPrev, "left"),
    (&["<Right>"], GraphNext, "right"),
    (&["<Up>"], GraphParent, "parent"),
    (&["<Down>"], GraphChild, "child"),
    (&["<CR>"], GraphEnter, "open"),
    (&["q", "<Esc>"], CloseGraph, "close"),
    (&["<C-o>"], ToggleDetail, "detail"),
    (&["/"], StartSearch, "search"),
    (&["n"], SearchNext, "next match"),
    (&["N"], SearchPrev, "prev match"),
    (&["0", "^"], GraphFirst, "first sibling"),
    (&["$"], GraphLast, "last sibling"),
    (&["gg"], GraphTop, "root"),
    (&["G"], GraphBottom, "leaf"),
    (&["<C-n>"], GraphGenNext, "next running"),
    (&["<C-p>"], GraphGenPrev, "prev running"),
];

const SEARCH_BINDINGS: &[Hinted] = &[
    (&["<CR>"], RunSearch, "search"),
    (&["<Esc>"], CancelSearch, "cancel"),
];

fn key_label(seq: &str) -> String {
    let Some(token) = seq.strip_prefix('<').and_then(|s| s.strip_suffix('>')) else {
        return seq.to_string();
    };
    match token {
        "Left" => "←".to_string(),
        "Right" => "→".to_string(),
        "Up" => "↑".to_string(),
        "Down" => "↓".to_string(),
        "CR" => "Enter".to_string(),
        _ => match token.strip_prefix("C-") {
            Some(key) => format!("Ctrl+{}", key.to_ascii_uppercase()),
            None => token.to_string(),
        },
    }
}

/// One legend entry: the keys as displayed, and what they do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hint {
    pub keys: String,
    pub label: &'static str,
}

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
    bindings: Vec<(Vec<Context>, Vec<Key>, Action)>,
    pending: Vec<KeyEvent>,
    graph_hints: Vec<Hint>,
    search_hints: Vec<Hint>,
}

impl Keymap {
    pub fn new() -> Keymap {
        let mut bindings: Vec<_> = BINDINGS
            .iter()
            .map(|(modes, seq, action)| (modes.to_vec(), parse(seq), *action))
            .collect();
        let mut register = |context: Context, table: &[Hinted]| -> Vec<Hint> {
            table
                .iter()
                .map(|&(seqs, action, label)| {
                    for seq in seqs {
                        bindings.push((vec![context], parse(seq), action));
                    }
                    let keys = seqs.iter().map(|s| key_label(s)).collect::<Vec<_>>().join("/");
                    Hint { keys, label }
                })
                .collect()
        };
        let graph_hints = register(Graph, GRAPH_BINDINGS);
        let search_hints = register(Search, SEARCH_BINDINGS);
        Keymap {
            bindings,
            pending: vec![],
            graph_hints,
            search_hints,
        }
    }

    pub fn hints(&self, context: Context) -> &[Hint] {
        match context {
            Graph => self.graph_hints.as_slice(),
            Search => self.search_hints.as_slice(),
            _ => &[],
        }
    }

    pub fn reset(&mut self) {
        self.pending.clear();
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn feed(&mut self, context: Context, ev: KeyEvent) -> Vec<Out> {
        self.pending.push(ev);
        let keys: Vec<Key> = self.pending.iter().map(|e| Key::from_event(*e)).collect();

        let mut prefix = false;
        for (modes, seq, action) in &self.bindings {
            if !modes.contains(&context) {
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
        out.extend(self.feed(context, last));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legend_keys_dispatch_their_actions() {
        let mut map = Keymap::new();
        for (context, table) in [(Graph, GRAPH_BINDINGS), (Search, SEARCH_BINDINGS)] {
            for &(seqs, expected, _) in table {
                for seq in seqs {
                    let mut out = vec![];
                    for key in parse(seq) {
                        out.extend(map.feed(context, KeyEvent::new(key.code, key.mods)));
                    }
                    assert!(
                        matches!(out.as_slice(), [Out::Action(a)] if *a == expected),
                        "{seq}"
                    );
                }
            }
        }
    }

    #[test]
    fn legend_labels_keys_readably() {
        let map = Keymap::new();
        let shown = |context| {
            map.hints(context)
                .iter()
                .map(|h| format!("{} {}", h.keys, h.label))
                .collect::<Vec<_>>()
        };
        let graph = shown(Graph);
        assert!(graph.contains(&"↑ parent".to_string()));
        assert!(graph.contains(&"q/Esc close".to_string()));
        assert!(graph.contains(&"0/^ first sibling".to_string()));
        assert!(graph.contains(&"Ctrl+N next running".to_string()));
        assert_eq!(shown(Search), ["Enter search", "Esc cancel"]);
    }
}
