use std::path::Path;

use rai_ai::StopReason;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::{
    Body, ForkKind, Generation, GenerationState, Node, NodeId, NodeKind, NodeStatus, SandboxMode,
    SpawnRef, TurnPayload, UserPayload, fork_directive, now_ms,
};

type Result<T> = std::result::Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    format!("database error: {e}")
}

const SCHEMA_VERSION: i64 = 5;

const SCHEMA: &str = "
CREATE TABLE nodes(
  id               TEXT PRIMARY KEY,
  parent_id        TEXT NULL REFERENCES nodes(id),
  kind             TEXT NOT NULL,
  payload          TEXT NOT NULL,
  status           TEXT NOT NULL,
  stop_reason      TEXT NULL,
  exchange_root_id TEXT NOT NULL,
  fork_kind        TEXT NULL,
  created_at       INTEGER NOT NULL,
  spawned_by_turn  TEXT NULL,
  spawned_by_call  TEXT NULL,
  spawned_fork     INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX nodes_parent ON nodes(parent_id);
CREATE INDEX nodes_spawned_by ON nodes(spawned_by_turn);
CREATE INDEX nodes_exchange ON nodes(exchange_root_id);
CREATE INDEX nodes_status ON nodes(status);
CREATE VIRTUAL TABLE nodes_fts USING fts5(node_id UNINDEXED, text);
CREATE TABLE generations(
  id           TEXT PRIMARY KEY,
  root_user_id TEXT NOT NULL,
  leaf_node_id TEXT NOT NULL,
  state        TEXT NOT NULL,
  model        TEXT NOT NULL,
  sandbox_id   TEXT NOT NULL,
  sandbox_mode TEXT NOT NULL,
  started_at   INTEGER NOT NULL,
  finished_at  INTEGER NULL,
  error        TEXT NULL
);
CREATE INDEX generations_state ON generations(state);
CREATE INDEX generations_root ON generations(root_user_id);
";

const MIGRATE_3_TO_4: &str = "
ALTER TABLE nodes ADD COLUMN spawned_by_turn TEXT NULL;
ALTER TABLE nodes ADD COLUMN spawned_by_call TEXT NULL;
CREATE INDEX nodes_spawned_by ON nodes(spawned_by_turn);
";

const MIGRATE_4_TO_5: &str = "
ALTER TABLE nodes ADD COLUMN spawned_fork INTEGER NOT NULL DEFAULT 0;
";

fn cols(prefix: &str) -> String {
    [
        "id",
        "parent_id",
        "kind",
        "payload",
        "status",
        "stop_reason",
        "exchange_root_id",
        "fork_kind",
        "created_at",
        "spawned_by_turn",
        "spawned_by_call",
        "spawned_fork",
    ]
    .iter()
    .map(|c| format!("{prefix}{c}"))
    .collect::<Vec<_>>()
    .join(", ")
}

fn row_to_node(row: &Row) -> rusqlite::Result<Node> {
    let kind: String = row.get(2)?;
    let payload: String = row.get(3)?;
    let status: String = row.get(4)?;
    let stop_reason: Option<String> = row.get(5)?;
    let fork_kind: Option<String> = row.get(7)?;
    let spawned_by_turn: Option<String> = row.get(9)?;
    let spawned_by_call: Option<String> = row.get(10)?;
    let spawned_fork: bool = row.get(11)?;

    let conv = |e: String| {
        rusqlite::Error::FromSqlConversionFailure(
            3,
            rusqlite::types::Type::Text,
            Box::<dyn std::error::Error + Send + Sync>::from(e),
        )
    };

    let body = match kind.as_str() {
        "user" => Body::User(
            serde_json::from_str::<UserPayload>(&payload).map_err(|e| conv(e.to_string()))?,
        ),
        "turn" => Body::Turn(
            serde_json::from_str::<TurnPayload>(&payload).map_err(|e| conv(e.to_string()))?,
        ),
        other => return Err(conv(format!("unknown node kind {other}"))),
    };

    Ok(Node {
        id: row.get(0)?,
        parent_id: row.get(1)?,
        body,
        status: NodeStatus::parse(&status).ok_or_else(|| conv(format!("bad status {status}")))?,
        stop_reason: stop_reason.as_deref().and_then(StopReason::parse),
        exchange_root_id: row.get(6)?,
        fork_kind: fork_kind.as_deref().and_then(ForkKind::parse),
        created_at: row.get(8)?,
        spawned_by: spawned_by_turn
            .zip(spawned_by_call)
            .map(|(turn_id, call_id)| SpawnRef {
                turn_id,
                call_id,
                fork: spawned_fork,
            }),
    })
}

const GENERATION_COLS: &str = "id, root_user_id, leaf_node_id, state, model, sandbox_id, sandbox_mode, started_at, finished_at, error";

fn row_to_generation(row: &Row) -> rusqlite::Result<Generation> {
    let state: String = row.get(3)?;
    let mode: String = row.get(6)?;
    let sandbox_mode = SandboxMode::parse(&mode).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            6,
            rusqlite::types::Type::Text,
            format!("unknown sandbox mode {mode}").into(),
        )
    })?;
    Ok(Generation {
        id: row.get(0)?,
        root_user_id: row.get(1)?,
        leaf_node_id: row.get(2)?,
        state: GenerationState::parse(&state).unwrap_or(GenerationState::Interrupted),
        model: row.get(4)?,
        sandbox_id: row.get(5)?,
        sandbox_mode,
        started_at: row.get(7)?,
        finished_at: row.get(8)?,
        error: row.get(9)?,
    })
}

fn payload_json(node: &Node) -> Result<String> {
    match &node.body {
        Body::User(u) => serde_json::to_string(u),
        Body::Turn(t) => serde_json::to_string(t),
    }
    .map_err(err)
}

fn fts_query(query: &str) -> Option<String> {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect();
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" "))
    }
}

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        let conn = Connection::open(path).map_err(err)?;
        conn.busy_timeout(std::time::Duration::from_secs(10))
            .map_err(err)?;
        conn.pragma_update(None, "journal_mode", "WAL").map_err(err)?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(err)?;
        conn.pragma_update(None, "foreign_keys", "ON").map_err(err)?;

        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(err)?;
        if version == 0 {
            let tx = conn.unchecked_transaction().map_err(err)?;
            tx.execute_batch(SCHEMA).map_err(err)?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)
                .map_err(err)?;
            tx.commit().map_err(err)?;
        } else if version == 3 || version == 4 {
            let tx = conn.unchecked_transaction().map_err(err)?;
            if version == 3 {
                tx.execute_batch(MIGRATE_3_TO_4).map_err(err)?;
            }
            tx.execute_batch(MIGRATE_4_TO_5).map_err(err)?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)
                .map_err(err)?;
            tx.commit().map_err(err)?;
        } else if version != SCHEMA_VERSION {
            return Err(format!(
                "database schema version {version} is not supported (expected {SCHEMA_VERSION})"
            ));
        }

        Ok(Store { conn })
    }

    fn reindex(&self, node: &Node) -> Result<()> {
        self.conn
            .execute("DELETE FROM nodes_fts WHERE node_id = ?1", [&node.id])
            .map_err(err)?;
        self.conn
            .execute(
                "INSERT INTO nodes_fts(node_id, text) VALUES (?1, ?2)",
                params![node.id, node.search_text()],
            )
            .map_err(err)?;
        Ok(())
    }

    pub fn insert_node(&self, node: &Node, generation: Option<&str>) -> Result<()> {
        let tx = self.conn.unchecked_transaction().map_err(err)?;
        self.conn
            .execute(
                "INSERT INTO nodes(id, parent_id, kind, payload, status, stop_reason, exchange_root_id, fork_kind, created_at, spawned_by_turn, spawned_by_call, spawned_fork)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    node.id,
                    node.parent_id,
                    node.kind().as_str(),
                    payload_json(node)?,
                    node.status.as_str(),
                    node.stop_reason.map(StopReason::as_str),
                    node.exchange_root_id,
                    node.fork_kind.map(ForkKind::as_str),
                    node.created_at,
                    node.spawned_by.as_ref().map(|s| &s.turn_id),
                    node.spawned_by.as_ref().map(|s| &s.call_id),
                    node.spawned_by.as_ref().is_some_and(|s| s.fork),
                ],
            )
            .map_err(err)?;
        if !node.status.is_running() {
            self.reindex(node)?;
        }
        if let Some(generation) = generation {
            self.conn
                .execute(
                    "UPDATE generations SET leaf_node_id = ?1 WHERE id = ?2",
                    params![node.id, generation],
                )
                .map_err(err)?;
        }
        tx.commit().map_err(err)
    }

    pub fn update_node(&self, node: &Node) -> Result<()> {
        let tx = self.conn.unchecked_transaction().map_err(err)?;
        self.conn
            .execute(
                "UPDATE nodes SET payload = ?1, status = ?2, stop_reason = ?3 WHERE id = ?4",
                params![
                    payload_json(node)?,
                    node.status.as_str(),
                    node.stop_reason.map(StopReason::as_str),
                    node.id,
                ],
            )
            .map_err(err)?;
        if !node.status.is_running() {
            self.reindex(node)?;
        }
        tx.commit().map_err(err)
    }

    pub fn node(&self, id: &str) -> Result<Option<Node>> {
        self.conn
            .query_row(
                &format!("SELECT {} FROM nodes WHERE id = ?1", cols("")),
                [id],
                row_to_node,
            )
            .optional()
            .map_err(err)
    }

    fn query_nodes(&self, sql: &str, params: impl rusqlite::Params) -> Result<Vec<Node>> {
        let mut stmt = self.conn.prepare_cached(sql).map_err(err)?;
        let rows = stmt.query_map(params, row_to_node).map_err(err)?;
        rows.collect::<rusqlite::Result<Vec<Node>>>().map_err(err)
    }

    pub fn children(&self, parent: Option<&str>) -> Result<Vec<Node>> {
        match parent {
            Some(parent) => self.query_nodes(
                &format!(
                    "SELECT {} FROM nodes WHERE parent_id = ?1 OR spawned_by_turn = ?1
                     ORDER BY spawned_by_turn IS NOT NULL, created_at, rowid",
                    cols("")
                ),
                [parent],
            ),
            None => self.query_nodes(
                &format!(
                    "SELECT {} FROM nodes WHERE parent_id IS NULL AND spawned_by_turn IS NULL
                     ORDER BY created_at, rowid",
                    cols("")
                ),
                [],
            ),
        }
    }

    pub fn subagents_of(&self, turn_id: &str) -> Result<Vec<Node>> {
        self.query_nodes(
            &format!(
                "SELECT {} FROM nodes WHERE spawned_by_turn = ?1 ORDER BY created_at, rowid",
                cols("")
            ),
            [turn_id],
        )
    }

    pub fn path(&self, id: &str) -> Result<Vec<Node>> {
        self.query_nodes(
            &format!(
                "WITH RECURSIVE path(id, parent_id, depth) AS (
                   SELECT id, parent_id, 0 FROM nodes WHERE id = ?1
                   UNION ALL
                   SELECT n.id, n.parent_id, p.depth + 1 FROM nodes n JOIN path p ON n.id = p.parent_id
                 )
                 SELECT {} FROM path p JOIN nodes n ON n.id = p.id ORDER BY p.depth DESC",
                cols("n.")
            ),
            [id],
        )
    }

    pub fn context_path(&self, id: &str) -> Result<Vec<Node>> {
        let mut path = self.display_path(id)?;
        if let Some(i) = path.iter().rposition(Node::is_reset) {
            path.drain(..i);
        }
        Ok(path)
    }

    pub fn display_path(&self, id: &str) -> Result<Vec<Node>> {
        let mut path = self.path(id)?;
        let Some(spawn) = path
            .first()
            .and_then(|n| n.spawned_by.clone())
            .filter(|s| s.fork)
        else {
            return Ok(path);
        };
        let mut above = self.path(&spawn.turn_id)?;
        let Some(turn) = above.last_mut().and_then(Node::turn_mut) else {
            return Err(format!("fork parent {} not found", spawn.turn_id));
        };
        turn.freeze_for_fork(&spawn.call_id);
        if let Body::User(u) = &mut path[0].body {
            u.text = fork_directive(&u.text);
        }
        above.append(&mut path);
        Ok(above)
    }

    pub fn graph_path(&self, id: &str) -> Result<Vec<Node>> {
        let mut path = self.path(id)?;
        while let Some(spawn) = path.first().and_then(|n| n.spawned_by.clone()) {
            let mut above = self.path(&spawn.turn_id)?;
            if above.is_empty() {
                break;
            }
            above.append(&mut path);
            path = above;
        }
        Ok(path)
    }

    pub fn exchange_chain(&self, user_id: &str) -> Result<Vec<Node>> {
        self.query_nodes(
            &format!(
                "SELECT {} FROM nodes WHERE exchange_root_id = ?1 ORDER BY created_at, rowid",
                cols("")
            ),
            [user_id],
        )
    }

    pub fn exchange_forks(&self, user_id: &str) -> Result<Vec<Node>> {
        let mut forks = self.query_nodes(
            &format!(
                "SELECT {} FROM nodes c JOIN nodes p ON c.parent_id = p.id
                 WHERE p.exchange_root_id = ?1 AND c.kind = 'user'
                 ORDER BY c.created_at, c.rowid",
                cols("c.")
            ),
            [user_id],
        )?;
        forks.extend(self.query_nodes(
            &format!(
                "SELECT {} FROM nodes c JOIN nodes p ON c.spawned_by_turn = p.id
                 WHERE p.exchange_root_id = ?1
                 ORDER BY c.created_at, c.rowid",
                cols("c.")
            ),
            [user_id],
        )?);
        forks.sort_by_key(|n| n.created_at);
        Ok(forks)
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<Node>> {
        let Some(q) = fts_query(query) else {
            return Ok(vec![]);
        };
        self.query_nodes(
            &format!(
                "SELECT {} FROM nodes_fts f JOIN nodes n ON n.id = f.node_id
                 WHERE nodes_fts MATCH ?1 ORDER BY n.created_at, n.rowid LIMIT ?2",
                cols("n.")
            ),
            params![q, limit as i64],
        )
    }

    pub fn has_turn_child(&self, id: &str) -> Result<bool> {
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM nodes WHERE parent_id = ?1 AND kind = ?2)",
                params![id, NodeKind::Turn.as_str()],
                |r| r.get(0),
            )
            .map_err(err)
    }

    pub fn recover(&self) -> Result<Vec<Node>> {
        let running = self.query_nodes(
            &format!(
                "SELECT {} FROM nodes WHERE status IN ('streaming', 'running_tools')",
                cols("")
            ),
            [],
        )?;

        let mut recovered = vec![];
        for mut node in running {
            node.mark_aborted();
            self.update_node(&node)?;
            recovered.push(node);
        }

        self.conn
            .execute(
                "UPDATE generations SET state = ?1, finished_at = ?2 WHERE state = ?3",
                params![
                    GenerationState::Interrupted.as_str(),
                    now_ms(),
                    GenerationState::Running.as_str()
                ],
            )
            .map_err(err)?;

        Ok(recovered)
    }

    pub fn insert_generation(&self, g: &Generation) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO generations(id, root_user_id, leaf_node_id, state, model, sandbox_id, sandbox_mode, started_at, finished_at, error)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    g.id,
                    g.root_user_id,
                    g.leaf_node_id,
                    g.state.as_str(),
                    g.model,
                    g.sandbox_id,
                    g.sandbox_mode.as_str(),
                    g.started_at,
                    g.finished_at,
                    g.error
                ],
            )
            .map_err(err)?;
        Ok(())
    }

    pub fn update_generation(&self, g: &Generation) -> Result<()> {
        self.conn
            .execute(
                "UPDATE generations SET leaf_node_id = ?1, state = ?2, finished_at = ?3, error = ?4 WHERE id = ?5",
                params![g.leaf_node_id, g.state.as_str(), g.finished_at, g.error, g.id],
            )
            .map_err(err)?;
        Ok(())
    }

    pub fn generation(&self, id: &str) -> Result<Option<Generation>> {
        self.conn
            .query_row(
                &format!("SELECT {GENERATION_COLS} FROM generations WHERE id = ?1"),
                [id],
                row_to_generation,
            )
            .optional()
            .map_err(err)
    }

    pub fn generation_for_user(&self, user_id: &str) -> Result<Option<Generation>> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {GENERATION_COLS} FROM generations WHERE root_user_id = ?1
                     ORDER BY started_at DESC LIMIT 1"
                ),
                [user_id],
                row_to_generation,
            )
            .optional()
            .map_err(err)
    }

    pub fn fork_kind_for(&self, parent: Option<&NodeId>) -> Result<ForkKind> {
        let Some(parent) = parent else {
            return Ok(ForkKind::Tail);
        };
        let Some(node) = self.node(parent)? else {
            return Err(format!("unknown node {parent}"));
        };
        if node.is_clean_end() && !self.has_turn_child(parent)? {
            Ok(ForkKind::Tail)
        } else {
            Ok(ForkKind::Interior)
        }
    }
}
