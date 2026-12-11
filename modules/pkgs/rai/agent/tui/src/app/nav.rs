use std::collections::HashSet;

use rai_protocol::{Generation, NodeId, NodeKind, Request};

use super::{App, Back, Pending};
use crate::graph::GraphSel;

impl App {
    fn spawned_root(&self, id: &NodeId) -> bool {
        self.cache
            .nodes
            .get(id)
            .is_some_and(|s| s.parent_id.is_none() && s.spawned_by.is_some())
    }

    pub fn tree_parent(&self, sel: &GraphSel) -> Option<GraphSel> {
        let id = match sel {
            GraphSel::Root => return None,
            GraphSel::Subagents(owner) => return Some(GraphSel::Node(owner.clone())),
            GraphSel::Node(id) => id,
        };
        let Some(s) = self.cache.nodes.get(id) else {
            self.cache.ancestors(id);
            return None;
        };
        let spawned = s.parent_id.is_none() && s.spawned_by.is_some();
        let Some(parent) = s
            .parent_id
            .clone()
            .or_else(|| s.spawned_by.as_ref().map(|spawn| spawn.turn_id.clone()))
        else {
            return Some(GraphSel::Root);
        };
        let owner = match self.graph.detailed {
            true => parent,
            false => match self.cache.nodes.get(&parent) {
                Some(p) => p.exchange_root_id.clone(),
                None => {
                    self.cache.ancestors(id);
                    return None;
                }
            },
        };
        Some(match spawned {
            true => GraphSel::Subagents(owner),
            false => GraphSel::Node(owner),
        })
    }

    fn graph_kids(&self, id: &NodeId) -> Option<(Vec<NodeId>, Vec<NodeId>)> {
        let kids = match self.graph.detailed {
            true => self.cache.children(Some(id))?,
            false => &self.cache.exchange(id)?.forks,
        };
        Some(kids.iter().cloned().partition(|c| !self.spawned_root(c)))
    }

    pub fn graph_subagents(&self, owner: &NodeId) -> Option<Vec<NodeId>> {
        self.graph_kids(owner).map(|(_, subagents)| subagents)
    }

    pub fn tree_children(&self, sel: &GraphSel) -> Option<Vec<GraphSel>> {
        match sel {
            GraphSel::Root => Some(
                self.cache
                    .children(None)?
                    .iter()
                    .cloned()
                    .map(GraphSel::Node)
                    .collect(),
            ),
            GraphSel::Node(id) => {
                let (forks, subagents) = self.graph_kids(id)?;
                let mut out: Vec<GraphSel> = forks.into_iter().map(GraphSel::Node).collect();
                if !subagents.is_empty() {
                    out.push(GraphSel::Subagents(id.clone()));
                }
                Some(out)
            }
            GraphSel::Subagents(owner) => Some(
                self.graph_subagents(owner)?
                    .into_iter()
                    .map(GraphSel::Node)
                    .collect(),
            ),
        }
    }

    fn tree_siblings(&self, sel: &GraphSel) -> Option<Vec<GraphSel>> {
        let parent = self.tree_parent(sel)?;
        self.tree_children(&parent)
    }

    pub fn active_markers(&self) -> HashSet<NodeId> {
        self.server
            .gens
            .values()
            .filter_map(|g| self.cache.ancestors(&g.root_user_id))
            .flatten()
            .cloned()
            .collect()
    }

    pub fn cursor_tree_item(&self) -> Option<NodeId> {
        let cursor = self.chat.cursor.clone()?;
        if self.graph.detailed {
            return Some(cursor);
        }
        let root = self
            .chat
            .conv
            .nodes
            .iter()
            .find(|n| n.id == cursor)
            .map(|n| n.exchange_root_id.clone())
            .or_else(|| self.cache.nodes.get(&cursor).map(|s| s.exchange_root_id.clone()));
        Some(root.unwrap_or(cursor))
    }

    pub(super) fn toggle_detail(&mut self) {
        self.graph.detailed = !self.graph.detailed;
        let root = |id: NodeId| match self.cache.nodes.get(&id) {
            Some(s) => s.exchange_root_id.clone(),
            None => id,
        };
        self.graph.sel = match self.graph.sel.clone() {
            GraphSel::Subagents(id) if self.graph.detailed => GraphSel::Node(id),
            GraphSel::Subagents(id) => GraphSel::Subagents(root(id)),
            GraphSel::Node(id) if !self.graph.detailed => GraphSel::Node(root(id)),
            sel => sel,
        };
        self.graph.off = (0, 0);
        self.graph.msg = None;
    }

    pub(super) fn graph_up(&mut self) {
        let sel = self.graph.sel.clone();
        if let Some(parent) = self.tree_parent(&sel) {
            self.graph.memory.insert(parent.clone(), sel);
            self.graph.sel = parent;
        }
    }

    pub(super) fn step_hit(&mut self, delta: isize) {
        let n = self.graph.hits.len();
        if n > 0 {
            self.graph.hit_idx = (self.graph.hit_idx as isize + delta).rem_euclid(n as isize) as usize;
            self.jump_to_hit();
        }
    }

    pub(super) fn jump_to_hit(&mut self) {
        let Some(hit) = self.graph.hits.get(self.graph.hit_idx) else {
            return;
        };
        let target = match self.graph.detailed {
            true => hit.id.clone(),
            false => hit.exchange_root_id.clone(),
        };
        let msg = format!(
            "Match {}/{}: {}",
            self.graph.hit_idx + 1,
            self.graph.hits.len(),
            hit.label
        );
        self.graph.sel = GraphSel::Node(target);
        self.info(msg);
    }

    pub(super) fn cycle_generation(&mut self, delta: isize) {
        let mut gens: Vec<&Generation> = self.server.gens.values().collect();
        gens.sort_by(|a, b| (a.started_at, &a.id).cmp(&(b.started_at, &b.id)));
        let targets: Vec<(NodeId, NodeId)> = gens
            .iter()
            .map(|g| {
                let target = match self.graph.detailed {
                    true => g.leaf_node_id.clone(),
                    false => g.root_user_id.clone(),
                };
                (target, g.root_user_id.clone())
            })
            .collect();
        if targets.is_empty() {
            self.info("No running generations");
            return;
        }
        let n = targets.len();
        let idx = match targets
            .iter()
            .position(|(t, _)| matches!(&self.graph.sel, GraphSel::Node(id) if id == t))
        {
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
        self.graph.sel = GraphSel::Node(target);
        self.info(format!("Generation {}/{n}: {label}", idx + 1));
    }

    pub fn move_sibling(&mut self, delta: isize) {
        let sel = self.graph.sel.clone();
        let Some(siblings) = self.tree_siblings(&sel) else {
            return;
        };
        let Some(pos) = siblings.iter().position(|s| *s == sel) else {
            return;
        };
        if let Some(sibling) = pos
            .checked_add_signed(delta)
            .and_then(|next| siblings.get(next))
        {
            self.graph.sel = sibling.clone();
        }
    }

    pub fn move_sibling_edge(&mut self, last: bool) {
        let sel = self.graph.sel.clone();
        let Some(siblings) = self.tree_siblings(&sel) else {
            return;
        };
        let edge = if last { siblings.last() } else { siblings.first() };
        if let Some(edge) = edge {
            self.graph.sel = edge.clone();
        }
    }

    pub(super) fn tree_enter(&mut self) {
        let sel = match self.graph.sel.clone() {
            GraphSel::Root => {
                self.new_conversation();
                return;
            }
            GraphSel::Subagents(_) => {
                self.graph_child();
                return;
            }
            GraphSel::Node(id) => id,
        };
        let summary = self.cache.nodes.get(&sel).cloned();
        let subagent = summary.as_ref().is_some_and(|s| {
            let root = match s.exchange_root_id == s.id {
                true => Some(s),
                false => self.cache.nodes.get(&s.exchange_root_id),
            };
            root.is_some_and(|r| r.spawned_by.is_some())
        });
        let subagent_root = subagent && summary.as_ref().is_some_and(|s| s.kind == NodeKind::User);

        if !self.graph.detailed || subagent_root {
            let Some(last) = self
                .cache
                .exchange(&sel)
                .map(|ex| ex.chain.last().cloned().unwrap_or(sel.clone()))
            else {
                self.info("Loading…");
                return;
            };
            let generation = self.server.gens.values().find(|g| g.root_user_id == sel);
            let running = generation.is_some()
                || self.cache.nodes.get(&last).is_some_and(|s| s.status.is_running());
            let target = generation.map_or(last, |g| g.leaf_node_id.clone());
            self.remember_return(subagent);
            self.set_cursor(Some(target), running);
            self.to_normal();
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
            self.to_insert();
        } else {
            self.set_cursor(Some(sel), s.status.is_running());
            self.to_normal();
        }
    }

    fn remember_return(&mut self, subagent: bool) {
        if !subagent {
            self.chat.back.clear();
        } else if self.chat.conv.spawned_by().is_none() {
            let generation = self.viewed_generation();
            self.chat.back.push(Back {
                cursor: self.chat.cursor.clone(),
                follow: self.chat.follow,
                generation,
            });
        }
    }

    pub(super) fn open_parent(&mut self) {
        let Some(spawn) = self.chat.conv.spawned_by().cloned() else {
            self.error("Not viewing a subagent");
            return;
        };
        let (cursor, follow) = match self.chat.back.pop() {
            Some(Back {
                generation: Some(generation),
                cursor,
                ..
            }) => match self.server.gens.get(&generation) {
                Some(g) => (Some(g.leaf_node_id.clone()), true),
                None => (
                    self.server.finished_leaf.get(&generation).cloned().or(cursor),
                    false,
                ),
            },
            Some(back) => (back.cursor, back.follow),
            None => {
                let running = self
                    .server
                    .gens
                    .values()
                    .any(|g| g.leaf_node_id == spawn.turn_id);
                (Some(spawn.turn_id), running)
            }
        };
        self.set_cursor(cursor, follow);
        self.to_normal();
    }

    pub(super) fn new_conversation(&mut self) {
        self.set_cursor(None, false);
        self.to_insert();
        self.info("New conversation");
    }
}
