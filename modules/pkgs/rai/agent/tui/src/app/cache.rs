use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
};

use rai_protocol::{ExchangeView, NodeId, NodeSummary, Request};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CacheKey {
    Children(Option<NodeId>),
    Exchange(NodeId),
    Ancestors(NodeId),
}

impl CacheKey {
    pub fn request(&self) -> Request {
        match self {
            CacheKey::Children(parent) => Request::Children {
                parent: parent.clone(),
            },
            CacheKey::Exchange(id) => Request::Exchange {
                user_id: id.clone(),
            },
            CacheKey::Ancestors(id) => Request::PathSummaries { node: id.clone() },
        }
    }
}

#[derive(Clone, Default)]
pub struct Exchange {
    pub chain: Vec<NodeId>,
    pub forks: Vec<NodeId>,
}

enum Entry {
    Ids(Vec<NodeId>),
    Exchange(Exchange),
}

#[derive(Default)]
pub struct Cache {
    pub nodes: HashMap<NodeId, NodeSummary>,
    entries: HashMap<CacheKey, Entry>,
    inflight: HashSet<CacheKey>,
    epochs: HashMap<CacheKey, u64>,
    misses: RefCell<HashSet<CacheKey>>,
}

impl Cache {
    fn get(&self, key: CacheKey) -> Option<&Entry> {
        let entry = self.entries.get(&key);
        if entry.is_none() {
            self.misses.borrow_mut().insert(key);
        }
        entry
    }

    pub fn children(&self, parent: Option<&NodeId>) -> Option<&[NodeId]> {
        match self.get(CacheKey::Children(parent.cloned()))? {
            Entry::Ids(ids) => Some(ids),
            Entry::Exchange(_) => None,
        }
    }

    pub fn ancestors(&self, id: &NodeId) -> Option<&[NodeId]> {
        match self.get(CacheKey::Ancestors(id.clone()))? {
            Entry::Ids(ids) => Some(ids),
            Entry::Exchange(_) => None,
        }
    }

    pub fn exchange(&self, id: &NodeId) -> Option<&Exchange> {
        match self.get(CacheKey::Exchange(id.clone()))? {
            Entry::Exchange(ex) => Some(ex),
            Entry::Ids(_) => None,
        }
    }

    pub fn cached_exchange(&self, id: &NodeId) -> Option<&Exchange> {
        match self.entries.get(&CacheKey::Exchange(id.clone()))? {
            Entry::Exchange(ex) => Some(ex),
            Entry::Ids(_) => None,
        }
    }

    pub fn insert_child(&mut self, parent: &Option<NodeId>, id: &NodeId, spawned: bool) {
        let Some(Entry::Ids(list)) = self.entries.get_mut(&CacheKey::Children(parent.clone())) else {
            return;
        };
        if list.contains(id) {
            return;
        }
        let at = match spawned {
            true => list.len(),
            false => list
                .iter()
                .position(|c| self.nodes.get(c).is_some_and(|s| s.spawned_by.is_some()))
                .unwrap_or(list.len()),
        };
        list.insert(at, id.clone());
    }

    pub fn exchange_mut(&mut self, id: &NodeId) -> Option<&mut Exchange> {
        match self.entries.get_mut(&CacheKey::Exchange(id.clone()))? {
            Entry::Exchange(ex) => Some(ex),
            Entry::Ids(_) => None,
        }
    }

    pub fn put(&mut self, s: NodeSummary) {
        self.nodes.insert(s.id.clone(), s);
    }

    fn put_all(&mut self, list: impl IntoIterator<Item = NodeSummary>) -> Vec<NodeId> {
        list.into_iter()
            .map(|s| {
                let id = s.id.clone();
                self.put(s);
                id
            })
            .collect()
    }

    pub fn take_misses(&mut self) -> Vec<(CacheKey, u64)> {
        let misses = self.misses.take();
        misses
            .into_iter()
            .filter(|key| !self.entries.contains_key(key) && self.inflight.insert(key.clone()))
            .map(|key| {
                let epoch = *self.epochs.entry(key.clone()).or_default();
                (key, epoch)
            })
            .collect()
    }

    pub fn accept(&mut self, key: &CacheKey, epoch: u64) -> bool {
        if self.epochs.get(key).copied().unwrap_or(0) != epoch {
            return false;
        }
        self.inflight.remove(key);
        true
    }

    pub fn store_ids(&mut self, key: CacheKey, list: Vec<NodeSummary>) {
        let ids = self.put_all(list);
        self.entries.insert(key, Entry::Ids(ids));
    }

    pub fn store_exchange(&mut self, id: NodeId, view: ExchangeView) {
        let ex = Exchange {
            chain: self.put_all(view.chain),
            forks: self.put_all(view.forks),
        };
        self.entries.insert(CacheKey::Exchange(id), Entry::Exchange(ex));
    }

    pub fn store_empty(&mut self, key: CacheKey) {
        let entry = match key {
            CacheKey::Exchange(_) => Entry::Exchange(Exchange::default()),
            _ => Entry::Ids(vec![]),
        };
        self.entries.insert(key, entry);
    }

    pub fn invalidate(&mut self, key: CacheKey) {
        self.entries.remove(&key);
        self.inflight.remove(&key);
        *self.epochs.entry(key).or_default() += 1;
    }

    pub fn invalidate_exchanges(&mut self) {
        let keys: Vec<CacheKey> = self
            .entries
            .keys()
            .chain(&self.inflight)
            .filter(|k| matches!(k, CacheKey::Exchange(_)))
            .cloned()
            .collect();
        for key in keys {
            self.invalidate(key);
        }
    }

    pub fn clear(&mut self) {
        self.nodes.clear();
        self.entries.clear();
        self.inflight.clear();
        for epoch in self.epochs.values_mut() {
            *epoch += 1;
        }
    }
}
