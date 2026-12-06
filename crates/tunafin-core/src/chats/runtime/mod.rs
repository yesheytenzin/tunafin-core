use super::agents::{registry, Agent, ModelOption, Permission, TurnRequest};
use super::context;
use super::store::{
    Chat, Delegation, Event, FoundMessage, Message, NewChat, NewDelegation, NewHandoff, Part,
    QueuedPrompt, Store,
};
use super::supervisor::{FinishedTurn, Outcome, Supervisor, TurnControl, DEFAULT_TURN_TIMEOUT};
use super::worktree;
use super::Settings;
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const DEFAULT_WAIT_MS: u64 = 600_000;
const POLL_INTERVAL: Duration = Duration::from_millis(100);
const MAX_DEPTH: i64 = 3;

const PREAMBLE: &str = "You are running inside Tunafin. The tunafin MCP tools let you start and inspect other agent threads: delegate_task, task_status, task_cancel, thread_send, thread_read, thread_list, thread_search, thread_wait, thread_configure, thread_transfer. A delegated child receives only its task, never this conversation, unless the delegation asks for a context transfer.\n\n";

#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachmentRequest {
    pub path: String,
    #[serde(default)]
    pub mime: Option<String>,
    #[serde(default)]
    pub bytes: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PromptReply {
    pub chat: String,
    pub queued: bool,
    pub mode: String,
    pub run: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct DelegateTask {
    pub task: String,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub isolation: Option<String>,
    #[serde(default)]
    pub context: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DelegateOptions {
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub permission: Option<String>,
    #[serde(default)]
    pub isolation: Option<String>,
    #[serde(default)]
    pub context: Option<String>,
    #[serde(default)]
    pub client_request: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Clone)]
struct RunInput {
    text: String,
    user_text: Option<String>,
    attachments: Vec<AttachmentRequest>,
    force_transfer: bool,
}

struct Run {
    turn: String,
    agent: String,
    model: Option<String>,
    cancel: Arc<AtomicBool>,
    steer: mpsc::Sender<String>,
    input: RunInput,
}

#[derive(Default)]
struct Slot {
    run: Option<Run>,
    queued: Vec<QueuedPrompt>,
}

enum Plan {
    Resume(String),
    Transfer(context::Transfer),
    Fresh,
}

impl Plan {
    fn json(&self) -> Value {
        match self {
            Plan::Resume(_) => json!({ "plan": "resume" }),
            Plan::Transfer(transfer) => json!({
                "plan": "transfer",
                "chars": transfer.chars,
                "truncated": transfer.truncated,
            }),
            Plan::Fresh => json!({ "plan": "fresh" }),
        }
    }

    fn chars(&self) -> usize {
        match self {
            Plan::Transfer(transfer) => transfer.chars,
            Plan::Resume(_) | Plan::Fresh => 0,
        }
    }
}

struct SettingsSnapshot {
    context_chars: usize,
    max_children: usize,
    max_total_children: usize,
    auto_wake: bool,
    preamble: bool,
    turn_timeout: Duration,
    default_agent: String,
    default_permission: String,
    default_effort: String,
    default_models: BTreeMap<String, String>,
    mcp_command: Option<Vec<String>>,
    chats_dir: PathBuf,
    worktrees: PathBuf,
}

pub struct Runtime {
    path: PathBuf,
    store: Mutex<Store>,
    adapters: BTreeMap<String, Arc<dyn Agent>>,
    slots: Mutex<HashMap<String, Slot>>,
    settings: SettingsSnapshot,
}

impl Runtime {
    pub fn open_with_settings(
        path: PathBuf,
        chats_dir: PathBuf,
        worktrees: PathBuf,
        settings: Settings,
    ) -> Result<Arc<Self>> {
        Self::build(path, registry(&settings.custom_agents), settings, chats_dir, worktrees)
    }

    pub fn with_agent(path: impl AsRef<Path>, agent: Arc<dyn Agent>) -> Result<Arc<Self>> {
        let mut adapters: BTreeMap<String, Arc<dyn Agent>> = BTreeMap::new();
        adapters.insert(agent.key().to_owned(), agent);
        let path = path.as_ref().to_path_buf();
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let chats = parent.join("chats");
        let worktrees = parent.join("worktrees");
        Self::build(path, adapters, Settings::default(), chats, worktrees)
    }

    fn build(
        path: PathBuf,
        adapters: BTreeMap<String, Arc<dyn Agent>>,
        settings: Settings,
        chats_dir: PathBuf,
        worktrees: PathBuf,
    ) -> Result<Arc<Self>> {
        let store = Store::open(&path)?;
        store.recover()?;
        let default_agent = if !settings.default_agent.is_empty() && adapters.contains_key(&settings.default_agent) {
            settings.default_agent.clone()
        } else {
            adapters.keys().next().cloned().unwrap_or_default()
        };
        let settings = SettingsSnapshot {
            context_chars: settings.context_chars,
            max_children: settings.max_children,
            max_total_children: settings.max_total_children,
            auto_wake: settings.auto_wake,
            preamble: settings.preamble,
            turn_timeout: if settings.turn_timeout == 0 {
                DEFAULT_TURN_TIMEOUT
            } else {
                Duration::from_secs(settings.turn_timeout)
            },
            default_agent,
            default_permission: settings.default_permission,
            default_effort: settings.default_effort,
            default_models: settings.default_models,
            mcp_command: settings.mcp_command,
            chats_dir,
            worktrees,
        };
        Ok(Arc::new(Self {
            path,
            store: Mutex::new(store),
            adapters,
            slots: Mutex::new(HashMap::new()),
            settings,
        }))
    }

    pub fn new_chat(
        &self,
        space: &str,
        title: &str,
        agent: Option<&str>,
        model: Option<&str>,
        permission: Option<&str>,
        cwd: &str,
    ) -> Result<Chat> {
        self.new_chat_with(space, None, title, agent, model, permission, cwd)
    }

    pub fn new_chat_with(
        &self,
        space: &str,
        machine: Option<&str>,
        title: &str,
        agent: Option<&str>,
        model: Option<&str>,
        permission: Option<&str>,
        cwd: &str,
    ) -> Result<Chat> {
        let agent = agent.unwrap_or(&self.settings.default_agent);
        self.adapter(agent)?;
        let model = model.or_else(|| self.settings.default_models.get(agent).map(String::as_str));
        let title = if title.trim().is_empty() { "New chat" } else { title.trim() };
        self.store().create_chat(NewChat {
            space,
            machine,
            title,
            agent,
            model,
            permission: Some(permission.unwrap_or(&self.settings.default_permission)),
            effort: Some(self.settings.default_effort.as_str()),
            cwd,
        })
    }

    pub fn chats(&self, include_archived: bool) -> Result<Vec<Chat>> {
        self.store().chats(include_archived)
    }

    pub fn threads(&self, include_archived: bool) -> Result<Vec<Chat>> {
        self.store().threads(include_archived)
    }

    pub fn chat(&self, id: &str) -> Result<Option<Chat>> {
        self.store().chat(id)
    }

    pub fn children(&self, parent: &str) -> Result<Vec<Chat>> {
        self.store().children(parent)
    }

    pub fn events(&self, chat: &str, after: i64, limit: usize) -> Result<Vec<Event>> {
        self.store().chat_events(chat, after, limit)
    }

    pub fn messages(&self, chat: &str, limit: usize) -> Result<Vec<Message>> {
        let mut messages = self.store().messages_for_chat(chat)?;
        if limit > 0 && messages.len() > limit {
            messages.drain(..messages.len() - limit);
        }
        Ok(messages)
    }

    pub fn state(&self, chat: &str) -> Result<Value> {
        let (cursor, outcome, status, queued) = {
            let store = self.store();
            let cursor = store.chat_cursor(chat)?;
            let outcome = store.sessions(chat)?.last().and_then(|session| match session.state.as_str() {
                "done" | "failed" | "interrupted" | "cancelled" => Some(session.state.clone()),
                _ => None,
            });
            let status = store.chat(chat)?.map_or_else(|| "idle".into(), |chat| chat.status);
            let queued = store.queued(chat)?.len();
            (cursor, outcome, status, queued)
        };
        let active = {
            let slots = self.slots();
            slots.get(chat).and_then(|slot| slot.run.as_ref()).map(|run| {
                json!({
                    "turn": run.turn,
                    "agent": run.agent,
                    "model": run.model,
                })
            })
        };
        let running = active.is_some();
        Ok(json!({
            "cursor": cursor,
            "running": running,
            "outcome": outcome,
            "status": status,
            "active": active,
            "queued": queued,
        }))
    }

    pub fn set_agent(&self, id: &str, agent: &str) -> Result<Chat> {
        self.adapter(agent)?;
        let store = self.store();
        store.set_chat_agent(id, agent)?;
        store.chat(id)?.ok_or_else(|| anyhow!("no chat {id:?}"))
    }

    pub fn set_model(&self, id: &str, model: Option<&str>) -> Result<Chat> {
        let store = self.store();
        store.set_chat_model(id, model)?;
        store.chat(id)?.ok_or_else(|| anyhow!("no chat {id:?}"))
    }

    pub fn set_permission(&self, id: &str, permission: Option<&str>) -> Result<Chat> {
        let store = self.store();
        store.set_chat_permission(id, permission)?;
        store.chat(id)?.ok_or_else(|| anyhow!("no chat {id:?}"))
    }

    pub fn set_effort(&self, id: &str, effort: Option<&str>) -> Result<Chat> {
        let store = self.store();
        store.set_chat_effort(id, effort)?;
        store.chat(id)?.ok_or_else(|| anyhow!("no chat {id:?}"))
    }

    pub fn import(&self, path: &Path) -> Result<(bool, usize)> {
        self.store().import_from(path, &self.settings.chats_dir)
    }
}

mod lifecycle;
mod runs;

#[cfg(test)]
mod tests;
