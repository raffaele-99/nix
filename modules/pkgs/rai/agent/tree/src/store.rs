use std::path::Path;

use rusqlite::{
    Connection, OptionalExtension, Row, ToSql, params,
    types::{FromSql, FromSqlError, FromSqlResult, ToSqlOutput, ValueRef},
};
use serde::{Serialize, de::DeserializeOwned};

use crate::{
    Body, ForkKind, Generation, GenerationState, Node, NodeId, NodeKind, NodeStatus, SpawnRef,
    fork_directive, now_ms,
};

type Result<T> = std::result::Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    format!("database error: {e}")
}

struct Sql<T>(T);

impl<T: Serialize> ToSql for Sql<T> {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        serde_plain::to_string(&self.0)
            .map(ToSqlOutput::from)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.into()))
    }
}

impl<T: DeserializeOwned> FromSql for Sql<T> {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        serde_plain::from_str(value.as_str()?)
            .map(Sql)
            .map_err(FromSqlError::other)
    }
}

fn get<T: DeserializeOwned>(row: &Row, column: &str) -> rusqlite::Result<T> {
    row.get::<_, Sql<T>>(column).map(|v| v.0)
}

fn get_opt<T: DeserializeOwned>(row: &Row, column: &str) -> rusqlite::Result<Option<T>> {
    row.get::<_, Option<Sql<T>>>(column).map(|v| v.map(|v| v.0))
}

const SCHEMA_VERSION: i64 = 1;

const SCHEMA: &str = "
CREATE TABLE nodes(
  seq              INTEGER PRIMARY KEY,
  id               TEXT NOT NULL UNIQUE,
  parent_id        TEXT NULL REFERENCES nodes(id),
  kind             TEXT NOT NULL,
  body             TEXT NOT NULL,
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
CREATE VIRTUAL TABLE nodes_fts USING fts5(text);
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

const NODE_COLS: &str = "n.id, n.parent_id, n.body, n.status, n.stop_reason, n.exchange_root_id, \
     n.fork_kind, n.created_at, n.spawned_by_turn, n.spawned_by_call, n.spawned_fork";

fn row_to_node(row: &Row) -> rusqlite::Result<Node> {
    let body: String = row.get("body")?;
    let body: Body = serde_json::from_str(&body).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, e.into())
    })?;
    let turn_id: Option<String> = row.get("spawned_by_turn")?;
    let call_id: Option<String> = row.get("spawned_by_call")?;
    let fork: bool = row.get("spawned_fork")?;
    Ok(Node {
        id: row.get("id")?,
        parent_id: row.get("parent_id")?,
        body,
        status: get(row, "status")?,
        stop_reason: get_opt(row, "stop_reason")?,
        exchange_root_id: row.get("exchange_root_id")?,
        fork_kind: get_opt(row, "fork_kind")?,
        created_at: row.get("created_at")?,
        spawned_by: turn_id
            .zip(call_id)
            .map(|(turn_id, call_id)| SpawnRef {
                turn_id,
                call_id,
                fork,
            }),
    })
}

const GENERATION_COLS: &str = "id, root_user_id, leaf_node_id, state, model, sandbox_id, sandbox_mode, started_at, finished_at, error";

fn row_to_generation(row: &Row) -> rusqlite::Result<Generation> {
    Ok(Generation {
        id: row.get("id")?,
        root_user_id: row.get("root_user_id")?,
        leaf_node_id: row.get("leaf_node_id")?,
        state: get(row, "state")?,
        model: row.get("model")?,
        sandbox_id: row.get("sandbox_id")?,
        sandbox_mode: get(row, "sandbox_mode")?,
        started_at: row.get("started_at")?,
        finished_at: row.get("finished_at")?,
        error: row.get("error")?,
    })
}

fn body_json(node: &Node) -> Result<String> {
    serde_json::to_string(&node.body).map_err(err)
}

fn fts_query(query: &str) -> Option<String> {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" "))
}

fn reindex(conn: &Connection, node: &Node) -> Result<()> {
    if node.status.is_running() {
        return Ok(());
    }
    conn.execute(
        "INSERT OR REPLACE INTO nodes_fts(rowid, text) VALUES ((SELECT seq FROM nodes WHERE id = ?1), ?2)",
        params![node.id, node.search_text()],
    )
    .map_err(err)?;
    Ok(())
}

fn update_node(conn: &Connection, node: &Node) -> Result<()> {
    conn.execute(
        "UPDATE nodes SET body = ?1, status = ?2, stop_reason = ?3 WHERE id = ?4",
        params![
            body_json(node)?,
            Sql(node.status),
            node.stop_reason.map(Sql),
            node.id,
        ],
    )
    .map_err(err)?;
    reindex(conn, node)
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
        } else if version != SCHEMA_VERSION {
            return Err(format!(
                "database schema version {version} is not supported (expected {SCHEMA_VERSION})"
            ));
        }

        Ok(Store { conn })
    }

    pub fn insert_node(&self, node: &Node, generation: Option<&str>) -> Result<()> {
        let tx = self.conn.unchecked_transaction().map_err(err)?;
        tx.execute(
            "INSERT INTO nodes(id, parent_id, kind, body, status, stop_reason, exchange_root_id, fork_kind, created_at, spawned_by_turn, spawned_by_call, spawned_fork)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                node.id,
                node.parent_id,
                Sql(node.kind()),
                body_json(node)?,
                Sql(node.status),
                node.stop_reason.map(Sql),
                node.exchange_root_id,
                node.fork_kind.map(Sql),
                node.created_at,
                node.spawned_by.as_ref().map(|s| &s.turn_id),
                node.spawned_by.as_ref().map(|s| &s.call_id),
                node.spawned_by.as_ref().is_some_and(|s| s.fork),
            ],
        )
        .map_err(err)?;
        reindex(&tx, node)?;
        if let Some(generation) = generation {
            tx.execute(
                "UPDATE generations SET leaf_node_id = ?1 WHERE id = ?2",
                params![node.id, generation],
            )
            .map_err(err)?;
        }
        tx.commit().map_err(err)
    }

    pub fn update_node(&self, node: &Node) -> Result<()> {
        let tx = self.conn.unchecked_transaction().map_err(err)?;
        update_node(&tx, node)?;
        tx.commit().map_err(err)
    }

    fn query_nodes(&self, sql: &str, params: impl rusqlite::Params) -> Result<Vec<Node>> {
        let mut stmt = self.conn.prepare_cached(sql).map_err(err)?;
        let rows = stmt.query_map(params, row_to_node).map_err(err)?;
        rows.collect::<rusqlite::Result<Vec<Node>>>().map_err(err)
    }

    pub fn node(&self, id: &str) -> Result<Option<Node>> {
        Ok(self
            .query_nodes(&format!("SELECT {NODE_COLS} FROM nodes n WHERE n.id = ?1"), [id])?
            .pop())
    }

    pub fn children(&self, parent: Option<&str>) -> Result<Vec<Node>> {
        match parent {
            Some(parent) => self.query_nodes(
                &format!(
                    "SELECT {NODE_COLS} FROM nodes n WHERE n.parent_id = ?1 OR n.spawned_by_turn = ?1
                     ORDER BY n.spawned_by_turn IS NOT NULL, n.created_at, n.seq"
                ),
                [parent],
            ),
            None => self.query_nodes(
                &format!(
                    "SELECT {NODE_COLS} FROM nodes n WHERE n.parent_id IS NULL AND n.spawned_by_turn IS NULL
                     ORDER BY n.created_at, n.seq"
                ),
                [],
            ),
        }
    }

    pub fn subagents_of(&self, turn_id: &str) -> Result<Vec<Node>> {
        self.query_nodes(
            &format!(
                "SELECT {NODE_COLS} FROM nodes n WHERE n.spawned_by_turn = ?1 ORDER BY n.created_at, n.seq"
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
                 SELECT {NODE_COLS} FROM path p JOIN nodes n ON n.id = p.id ORDER BY p.depth DESC"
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
        if let Some(u) = path[0].user_mut() {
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
                "SELECT {NODE_COLS} FROM nodes n WHERE n.exchange_root_id = ?1 ORDER BY n.created_at, n.seq"
            ),
            [user_id],
        )
    }

    pub fn exchange_forks(&self, user_id: &str) -> Result<Vec<Node>> {
        self.query_nodes(
            &format!(
                "SELECT {NODE_COLS} FROM nodes n JOIN nodes p
                   ON (n.parent_id = p.id AND n.kind = 'user') OR n.spawned_by_turn = p.id
                 WHERE p.exchange_root_id = ?1
                 ORDER BY n.created_at, n.seq"
            ),
            [user_id],
        )
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<Node>> {
        let Some(q) = fts_query(query) else {
            return Ok(vec![]);
        };
        self.query_nodes(
            &format!(
                "SELECT {NODE_COLS} FROM nodes_fts f JOIN nodes n ON n.seq = f.rowid
                 WHERE nodes_fts MATCH ?1 ORDER BY n.created_at, n.seq LIMIT ?2"
            ),
            params![q, limit as i64],
        )
    }

    pub fn has_turn_child(&self, id: &str) -> Result<bool> {
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM nodes WHERE parent_id = ?1 AND kind = ?2)",
                params![id, Sql(NodeKind::Turn)],
                |r| r.get(0),
            )
            .map_err(err)
    }

    pub fn recover(&self) -> Result<Vec<Node>> {
        let mut running = self.query_nodes(
            &format!("SELECT {NODE_COLS} FROM nodes n WHERE n.status IN (?1, ?2)"),
            params![Sql(NodeStatus::Streaming), Sql(NodeStatus::RunningTools)],
        )?;
        let tx = self.conn.unchecked_transaction().map_err(err)?;
        for node in &mut running {
            node.mark_aborted();
            update_node(&tx, node)?;
        }
        tx.execute(
            "UPDATE generations SET state = ?1, finished_at = ?2 WHERE state = ?3",
            params![
                Sql(GenerationState::Interrupted),
                now_ms(),
                Sql(GenerationState::Running)
            ],
        )
        .map_err(err)?;
        tx.commit().map_err(err)?;
        Ok(running)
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
                    Sql(g.state),
                    g.model,
                    g.sandbox_id,
                    Sql(g.sandbox_mode),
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
                params![g.leaf_node_id, Sql(g.state), g.finished_at, g.error, g.id],
            )
            .map_err(err)?;
        Ok(())
    }

    fn query_generation(&self, sql: &str, id: &str) -> Result<Option<Generation>> {
        self.conn
            .prepare_cached(sql)
            .and_then(|mut stmt| stmt.query_row([id], row_to_generation).optional())
            .map_err(err)
    }

    pub fn generation(&self, id: &str) -> Result<Option<Generation>> {
        self.query_generation(
            &format!("SELECT {GENERATION_COLS} FROM generations WHERE id = ?1"),
            id,
        )
    }

    pub fn generation_for_user(&self, user_id: &str) -> Result<Option<Generation>> {
        self.query_generation(
            &format!(
                "SELECT {GENERATION_COLS} FROM generations WHERE root_user_id = ?1
                 ORDER BY started_at DESC LIMIT 1"
            ),
            user_id,
        )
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
