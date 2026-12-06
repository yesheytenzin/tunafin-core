//! Chat threads: their store, agent adapters, supervisor and runtime, served
//! by the `chat.*` methods.

pub mod agents;
mod context;
mod runtime;
mod store;
mod supervisor;
mod worktree;

pub use agents::{Agent, AgentEvent, Claude, CommandAgent, ModelOption, Permission, Spawn, TurnRequest};
pub use runtime::{AttachmentRequest, DelegateOptions, DelegateTask, PromptReply, Runtime};
pub use store::{
    AgentSetting, Attachment, Chat, Delegation, Event, FoundMessage, Handoff, Message, NewChat, NewDelegation,
    NewHandoff, NewSession, Part, QueuedPrompt, Session, Store, Turn, SCHEMA_VERSION,
};
pub use supervisor::{FinishedTurn, Outcome, Supervisor, TurnControl, DEFAULT_TURN_TIMEOUT};

use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct CustomAgent {
    pub name: String,
    pub argv: Vec<String>,
    pub models: Vec<String>,
}

/// Chat defaults, adapter definitions and limits, from `[chats]` in config.toml
/// or the app's JSON snapshot.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub default_agent: String,
    pub default_permission: String,
    pub default_effort: String,
    #[serde(alias = "default_model")]
    pub default_models: BTreeMap<String, String>,
    pub context_chars: usize,
    pub max_children: usize,
    pub max_total_children: usize,
    pub auto_wake: bool,
    pub preamble: bool,
    pub turn_timeout: u64,
    pub storage: Option<String>,
    pub transcript_limit: usize,
    pub mcp_command: Option<Vec<String>>,
    pub custom_agents: BTreeMap<String, CustomAgent>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            default_agent: "claude".into(),
            default_permission: "supervised".into(),
            default_effort: "medium".into(),
            default_models: BTreeMap::new(),
            context_chars: 100_000,
            max_children: 4,
            max_total_children: 8,
            auto_wake: true,
            preamble: true,
            turn_timeout: DEFAULT_TURN_TIMEOUT.as_secs(),
            storage: None,
            transcript_limit: 0,
            mcp_command: None,
            custom_agents: BTreeMap::new(),
        }
    }
}

static STATE: OnceLock<PathBuf> = OnceLock::new();
enum State {
    Pending(Settings),
    Built(Result<Arc<Runtime>, String>),
}

pub enum SettingsError {
    Locked,
    Invalid(String),
}

static CHATS: Mutex<Option<State>> = Mutex::new(None);

pub fn init(state: PathBuf, settings: Settings) {
    let _ = STATE.set(state);
    let mut chats = CHATS.lock().unwrap_or_else(|error| error.into_inner());
    if chats.is_none() {
        *chats = Some(State::Pending(settings));
    }
}

pub fn runtime() -> Result<Arc<Runtime>, String> {
    let mut chats = CHATS.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(State::Built(result)) = chats.as_ref() {
        return result.clone();
    }
    let settings = match chats.take() {
        Some(State::Pending(settings)) => settings,
        _ => Settings::default(),
    };
    let result = build(settings);
    *chats = Some(State::Built(result.clone()));
    result
}

pub fn set_settings(value: Value) -> Result<Value, SettingsError> {
    let settings: Settings =
        serde_json::from_value(value).map_err(|error| SettingsError::Invalid(format!("chats settings: {error}")))?;
    let mut chats = CHATS.lock().unwrap_or_else(|error| error.into_inner());
    if matches!(chats.as_ref(), Some(State::Built(_))) {
        return Err(SettingsError::Locked);
    }
    *chats = Some(State::Pending(settings));
    Ok(json!({ "applied": true }))
}

fn build(settings: Settings) -> Result<Arc<Runtime>, String> {
    let state = state_dir()?;
    let chats = state.join("chats");
    let worktrees = state.join("worktrees");
    for dir in [&chats, &worktrees] {
        std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    }
    Runtime::open_with_settings(state.join("chats.db"), chats, worktrees, settings)
        .map_err(|error| format!("{error:#}"))
}

fn state_dir() -> Result<PathBuf, String> {
    match STATE.get() {
        Some(state) => Ok(state.clone()),
        None => crate::paths::Paths::from_env()
            .map(|paths| paths.state)
            .map_err(|error| format!("{}: {}", error.message, error.hint)),
    }
}
