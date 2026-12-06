use anyhow::{bail, Result};
use rusqlite::types::Type;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

mod chats;
mod delegations;
mod import;
mod rows;
use rows::*;
#[cfg(test)]
mod tests;

pub const SCHEMA_VERSION: i64 = 6;

const SCHEMA: &str = r#"
CREATE TABLE chat (
    id TEXT PRIMARY KEY,
    space TEXT NOT NULL,
    machine TEXT,
    title TEXT NOT NULL,
    agent TEXT NOT NULL,
    model TEXT,
    permission TEXT,
    cwd TEXT NOT NULL,
    created INTEGER NOT NULL,
    updated INTEGER NOT NULL,
    archived INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE turn (
    id TEXT PRIMARY KEY,
    chat TEXT NOT NULL REFERENCES chat(id) ON DELETE CASCADE,
    idx INTEGER NOT NULL,
    role TEXT NOT NULL,
    agent TEXT,
    model TEXT,
    created INTEGER NOT NULL,
    UNIQUE (chat, idx)
);
CREATE TABLE message (
    id TEXT PRIMARY KEY,
    turn TEXT NOT NULL REFERENCES turn(id) ON DELETE CASCADE,
    role TEXT NOT NULL,
    parts TEXT NOT NULL,
    tokens INTEGER,
    cost REAL,
    status TEXT NOT NULL,
    created INTEGER NOT NULL
);
CREATE TABLE session (
    id TEXT PRIMARY KEY,
    chat TEXT NOT NULL REFERENCES chat(id) ON DELETE CASCADE,
    turn_start TEXT REFERENCES turn(id) ON DELETE SET NULL,
    agent TEXT NOT NULL,
    model TEXT,
    argv TEXT NOT NULL,
    cwd TEXT NOT NULL,
    pid INTEGER,
    state TEXT NOT NULL,
    started INTEGER NOT NULL,
    ended INTEGER,
    resume_token TEXT
);
CREATE TABLE event (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    cursor INTEGER NOT NULL,
    kind TEXT NOT NULL,
    payload TEXT NOT NULL,
    created INTEGER NOT NULL,
    UNIQUE (session, cursor)
);
CREATE TABLE delegation (
    id TEXT PRIMARY KEY,
    parent_chat TEXT NOT NULL REFERENCES chat(id) ON DELETE CASCADE,
    parent_turn TEXT NOT NULL REFERENCES turn(id) ON DELETE CASCADE,
    child_chat TEXT NOT NULL REFERENCES chat(id) ON DELETE CASCADE,
    purpose TEXT,
    created INTEGER NOT NULL
);
CREATE TABLE attachment (
    id TEXT PRIMARY KEY,
    chat TEXT NOT NULL REFERENCES chat(id) ON DELETE CASCADE,
    message TEXT REFERENCES message(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    mime TEXT,
    bytes INTEGER NOT NULL,
    created INTEGER NOT NULL
);
CREATE TABLE agent_setting (
    agent TEXT PRIMARY KEY,
    model TEXT,
    permission TEXT,
    extra TEXT NOT NULL DEFAULT '{}'
);
CREATE INDEX chat_space ON chat (space, updated DESC);
CREATE INDEX turn_chat ON turn (chat, idx);
CREATE INDEX message_turn ON message (turn, created);
CREATE INDEX session_chat ON session (chat, started);
CREATE INDEX session_state ON session (state);
CREATE INDEX delegation_parent ON delegation (parent_chat);
CREATE INDEX delegation_child ON delegation (child_chat);
CREATE INDEX attachment_chat ON attachment (chat, created);
"#;

const MIGRATION_V3: &str = r#"
ALTER TABLE delegation ADD COLUMN context TEXT;
"#;

const MIGRATION_V4: &str = r#"
ALTER TABLE chat ADD COLUMN snoozed_until INTEGER;
"#;

const MIGRATION_V5: &str = r#"
ALTER TABLE chat ADD COLUMN branch TEXT;
"#;

const MIGRATION_V6: &str = r#"
ALTER TABLE chat ADD COLUMN effort TEXT;
UPDATE chat SET effort = 'medium' WHERE effort IS NULL;
"#;

const MIGRATION: &str = r#"
ALTER TABLE chat ADD COLUMN parent_chat TEXT REFERENCES chat(id) ON DELETE CASCADE;
ALTER TABLE chat ADD COLUMN parent_turn TEXT REFERENCES turn(id) ON DELETE SET NULL;
ALTER TABLE chat ADD COLUMN depth INTEGER NOT NULL DEFAULT 0;
ALTER TABLE chat ADD COLUMN kind TEXT NOT NULL DEFAULT 'root';
ALTER TABLE chat ADD COLUMN status TEXT NOT NULL DEFAULT 'idle';
ALTER TABLE chat ADD COLUMN status_at INTEGER NOT NULL DEFAULT 0;
ALTER TABLE chat ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;
ALTER TABLE chat ADD COLUMN settled_at INTEGER;
ALTER TABLE chat ADD COLUMN unread INTEGER NOT NULL DEFAULT 0;
ALTER TABLE turn ADD COLUMN state TEXT NOT NULL DEFAULT 'done';
ALTER TABLE turn ADD COLUMN context TEXT;
ALTER TABLE message ADD COLUMN consumed INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session ADD COLUMN context TEXT;
ALTER TABLE session ADD COLUMN error TEXT;
ALTER TABLE delegation ADD COLUMN agent TEXT;
ALTER TABLE delegation ADD COLUMN model TEXT;
ALTER TABLE delegation ADD COLUMN status TEXT NOT NULL DEFAULT 'done';
ALTER TABLE delegation ADD COLUMN result TEXT;
ALTER TABLE delegation ADD COLUMN result_message TEXT;
ALTER TABLE delegation ADD COLUMN started INTEGER;
ALTER TABLE delegation ADD COLUMN ended INTEGER;
ALTER TABLE delegation ADD COLUMN isolation TEXT;
ALTER TABLE delegation ADD COLUMN worktree TEXT;
ALTER TABLE delegation ADD COLUMN client_request TEXT;
ALTER TABLE delegation ADD COLUMN child_run TEXT;
ALTER TABLE delegation ADD COLUMN delivered INTEGER NOT NULL DEFAULT 0;
CREATE TABLE queued_prompt (
  id TEXT PRIMARY KEY,
  chat TEXT NOT NULL REFERENCES chat(id) ON DELETE CASCADE,
  text TEXT NOT NULL,
  attachments TEXT NOT NULL DEFAULT '[]',
  mode TEXT NOT NULL DEFAULT 'queue',
  created INTEGER NOT NULL
);
CREATE TABLE handoff (
  id TEXT PRIMARY KEY,
  chat TEXT NOT NULL REFERENCES chat(id) ON DELETE CASCADE,
  from_agent TEXT, from_model TEXT, to_agent TEXT, to_model TEXT,
  text TEXT NOT NULL, chars INTEGER NOT NULL, created INTEGER NOT NULL
);
CREATE UNIQUE INDEX delegation_request ON delegation (parent_turn, client_request)
  WHERE client_request IS NOT NULL;
CREATE INDEX chat_parent ON chat (parent_chat);
CREATE INDEX queue_chat ON queued_prompt (chat, created);
CREATE INDEX delegation_status ON delegation (status);
UPDATE message SET status = 'interrupted' WHERE status = 'streaming';
UPDATE delegation SET status = COALESCE(
  (SELECT session.state FROM session WHERE session.chat = delegation.child_chat
    ORDER BY session.started DESC LIMIT 1),
  'done');
"#;

const CHAT_COLUMNS: &str = "id, space, machine, title, agent, model, permission, effort, cwd, created, updated, archived, parent_chat, parent_turn, depth, kind, status, status_at, pinned, settled_at, unread, snoozed_until, branch";
const TURN_COLUMNS: &str = "id, chat, idx, role, agent, model, created, state, context";
const MESSAGE_COLUMNS: &str = "id, turn, role, parts, tokens, cost, status, created, consumed";
const SESSION_COLUMNS: &str =
    "id, chat, turn_start, agent, model, argv, cwd, pid, state, started, ended, resume_token, context, error";
const DELEGATION_COLUMNS: &str = "id, parent_chat, parent_turn, child_chat, purpose, created, agent, model, status, result, result_message, started, ended, isolation, worktree, client_request, child_run, context, delivered";

#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Chat {
    pub id: String,
    pub space: String,
    pub machine: Option<String>,
    pub title: String,
    pub agent: String,
    pub model: Option<String>,
    pub permission: Option<String>,
    pub effort: Option<String>,
    pub cwd: String,
    pub created: i64,
    pub updated: i64,
    pub archived: bool,
    pub parent_chat: Option<String>,
    pub parent_turn: Option<String>,
    pub depth: i64,
    pub kind: String,
    pub status: String,
    pub status_at: i64,
    pub pinned: bool,
    pub settled_at: Option<i64>,
    pub unread: bool,
    pub snoozed_until: Option<i64>,
    pub branch: Option<String>,
}

pub struct NewChat<'a> {
    pub space: &'a str,
    pub machine: Option<&'a str>,
    pub title: &'a str,
    pub agent: &'a str,
    pub model: Option<&'a str>,
    pub permission: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub cwd: &'a str,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Turn {
    pub id: String,
    pub chat: String,
    pub idx: i64,
    pub role: String,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub created: i64,
    pub state: String,
    pub context: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    Text { text: String },
    Thinking { text: String },
    Tool { name: String, call_id: Option<String>, input: Value, output: Option<Value>, status: String },
    Diff { path: String, patch: String },
    File { path: String, mime: Option<String> },
    Error { message: String },
    Divider { text: String },
}

#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Message {
    pub id: String,
    pub turn: String,
    pub role: String,
    pub parts: Vec<Part>,
    pub tokens: Option<i64>,
    pub cost: Option<f64>,
    pub status: String,
    pub created: i64,
    pub consumed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FoundMessage {
    pub chat: String,
    pub message: Message,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub chat: String,
    pub turn_start: Option<String>,
    pub agent: String,
    pub model: Option<String>,
    pub argv: Vec<String>,
    pub cwd: String,
    pub pid: Option<i64>,
    pub state: String,
    pub started: i64,
    pub ended: Option<i64>,
    pub resume_token: Option<String>,
    pub context: Option<Value>,
    pub error: Option<String>,
}

pub struct NewSession<'a> {
    pub chat: &'a str,
    pub turn: Option<&'a str>,
    pub agent: &'a str,
    pub model: Option<&'a str>,
    pub argv: &'a [String],
    pub cwd: &'a str,
    pub pid: Option<u32>,
    pub context: Option<&'a Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Event {
    pub id: i64,
    pub session: String,
    pub cursor: i64,
    pub kind: String,
    pub payload: Value,
    pub created: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Delegation {
    pub id: String,
    pub parent_chat: String,
    pub parent_turn: String,
    pub child_chat: String,
    pub purpose: Option<String>,
    pub created: i64,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub status: String,
    pub result: Option<String>,
    pub result_message: Option<String>,
    pub started: Option<i64>,
    pub ended: Option<i64>,
    pub isolation: Option<String>,
    pub worktree: Option<String>,
    pub client_request: Option<String>,
    pub child_run: Option<String>,
    pub context: Option<String>,
    pub delivered: bool,
}

pub struct NewDelegation<'a> {
    pub parent_chat: &'a str,
    pub parent_turn: &'a str,
    pub child_chat: &'a str,
    pub purpose: Option<&'a str>,
    pub agent: Option<&'a str>,
    pub model: Option<&'a str>,
    pub isolation: Option<&'a str>,
    pub client_request: Option<&'a str>,
    pub context: Option<&'a str>,
    pub status: &'a str,
}

#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct QueuedPrompt {
    pub id: String,
    pub chat: String,
    pub text: String,
    pub attachments: String,
    pub mode: String,
    pub created: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Handoff {
    pub id: String,
    pub chat: String,
    pub from_agent: Option<String>,
    pub from_model: Option<String>,
    pub to_agent: Option<String>,
    pub to_model: Option<String>,
    pub text: String,
    pub chars: i64,
    pub created: i64,
}

pub struct NewHandoff<'a> {
    pub chat: &'a str,
    pub from_agent: Option<&'a str>,
    pub from_model: Option<&'a str>,
    pub to_agent: Option<&'a str>,
    pub to_model: Option<&'a str>,
    pub text: &'a str,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Attachment {
    pub id: String,
    pub chat: String,
    pub message: Option<String>,
    pub path: String,
    pub mime: Option<String>,
    pub bytes: i64,
    pub created: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentSetting {
    pub agent: String,
    pub model: Option<String>,
    pub permission: Option<String>,
    pub extra: Value,
}

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA journal_mode=WAL;")?;
        Self::prepare(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::prepare(Connection::open_in_memory()?)
    }

    fn prepare(conn: Connection) -> Result<Self> {
        conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;")?;
        let mut store = Store { conn };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&mut self) -> Result<()> {
        let version: i64 = self.conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            bail!("database schema {version} is newer than this build's {SCHEMA_VERSION}");
        }
        if version < 1 {
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch(SCHEMA)?;
            tx.pragma_update(None, "user_version", 1)?;
            tx.commit()?;
        }
        if version < 2 {
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch(MIGRATION)?;
            tx.pragma_update(None, "user_version", 2)?;
            tx.commit()?;
        }
        if version < 3 {
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch(MIGRATION_V3)?;
            tx.pragma_update(None, "user_version", 3)?;
            tx.commit()?;
        }
        if version < 4 {
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch(MIGRATION_V4)?;
            tx.pragma_update(None, "user_version", 4)?;
            tx.commit()?;
        }
        if version < 5 {
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch(MIGRATION_V5)?;
            tx.pragma_update(None, "user_version", 5)?;
            tx.commit()?;
        }
        if version < 6 {
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch(MIGRATION_V6)?;
            tx.pragma_update(None, "user_version", 6)?;
            tx.commit()?;
        }
        Ok(())
    }

}
