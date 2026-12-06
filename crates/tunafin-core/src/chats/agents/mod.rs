mod claude;
mod codex;
mod omp;
mod opencode;
mod pi;

pub use claude::Claude;
pub use codex::Codex;
pub use omp::Omp;
pub use opencode::OpenCode;
pub use pi::Pi;

use claude::find_on_path;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    Plan,
    Ask,
    AcceptEdits,
    Bypass,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
pub struct ModelOption {
    pub id: String,
    pub label: String,
    pub context: Option<usize>,
}

/// One thinking-effort level an agent accepts, in increasing order.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct EffortOption {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct TurnRequest {
    pub prompt: String,
    pub user_text: Option<String>,
    pub model: Option<String>,
    pub permission: Permission,
    pub effort: Option<String>,
    pub resume: Option<String>,
    pub cwd: PathBuf,
    pub chat: String,
    pub turn: String,
    pub mcp_config: Option<PathBuf>,
    pub environment: Vec<(String, String)>,
    pub context: Option<Value>,
}

#[derive(Clone, Debug)]
pub struct Spawn {
    pub program: PathBuf,
    pub args: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    Init {
        session: Option<String>,
        model: Option<String>,
    },
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    ToolUse {
        call_id: Option<String>,
        name: String,
        input: Value,
    },
    ToolResult {
        call_id: Option<String>,
        content: Value,
        is_error: bool,
    },
    Result {
        text: Option<String>,
        session: Option<String>,
        cost: Option<f64>,
        tokens: Option<i64>,
        is_error: bool,
    },
    Error {
        message: String,
    },
    Stderr {
        line: String,
    },
    Other {
        raw: Value,
    },
}

impl AgentEvent {
    pub fn kind(&self) -> &'static str {
        match self {
            AgentEvent::Init { .. } => "init",
            AgentEvent::Text { .. } => "text",
            AgentEvent::Thinking { .. } => "thinking",
            AgentEvent::ToolUse { .. } => "tool_use",
            AgentEvent::ToolResult { .. } => "tool_result",
            AgentEvent::Result { .. } => "result",
            AgentEvent::Error { .. } => "error",
            AgentEvent::Stderr { .. } => "stderr",
            AgentEvent::Other { .. } => "other",
        }
    }
}

pub trait Agent: Send + Sync {
    fn key(&self) -> &str;
    fn name(&self) -> &str;
    fn installed(&self) -> Option<PathBuf>;
    fn models(&self) -> Vec<String>;

    fn model_options(&self) -> Vec<ModelOption> {
        self.models()
            .into_iter()
            .map(|id| ModelOption { label: id.clone(), id, context: None })
            .collect()
    }

    fn supports_resume(&self, from_model: Option<&str>, to_model: Option<&str>) -> bool {
        from_model == to_model
    }

    fn supports_steering(&self) -> bool {
        false
    }

    /// Thinking-effort levels this agent accepts, in increasing order.
    /// Empty when the agent has no effort control.
    fn effort_levels(&self) -> Vec<EffortOption> {
        Vec::new()
    }

    fn closes_stdin_after_prompt(&self) -> bool {
        false
    }

    fn probes_models(&self) -> bool {
        false
    }

    fn probe_models(&self) -> Option<Result<Vec<ModelOption>, String>> {
        None
    }

    fn spawn(&self, program: &Path, request: &TurnRequest) -> Spawn;
    fn prompt_line(&self, prompt: &str) -> String;
    fn parse(&self, line: &str) -> Vec<AgentEvent>;
}

/// The requested effort level when the adapter supports it, else None.
/// Unknown or stale values never reach the CLI.
pub(crate) fn supported_effort(levels: &[EffortOption], requested: &Option<String>) -> Option<String> {
    let wanted = requested.as_deref()?.trim().to_lowercase();
    levels.iter().any(|option| option.id == wanted).then(|| wanted)
}

pub struct CommandAgent {
    key: String,
    name: String,
    argv: Vec<String>,
    models: Vec<String>,
}

impl CommandAgent {
    pub fn new(key: impl Into<String>, config: &super::CustomAgent) -> Self {
        let key = key.into();
        let name = if config.name.is_empty() { key.clone() } else { config.name.clone() };
        Self { key, name, argv: config.argv.clone(), models: config.models.clone() }
    }
}

impl Agent for CommandAgent {
    fn key(&self) -> &str {
        &self.key
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn installed(&self) -> Option<PathBuf> {
        self.argv.first().and_then(|program| find_on_path(program))
    }

    fn models(&self) -> Vec<String> {
        self.models.clone()
    }

    fn supports_steering(&self) -> bool {
        true
    }

    fn supports_resume(&self, _from_model: Option<&str>, _to_model: Option<&str>) -> bool {
        false
    }

    fn spawn(&self, program: &Path, _request: &TurnRequest) -> Spawn {
        Spawn { program: program.to_path_buf(), args: self.argv.iter().skip(1).cloned().collect() }
    }

    fn prompt_line(&self, prompt: &str) -> String {
        format!("{prompt}\n")
    }

    fn parse(&self, line: &str) -> Vec<AgentEvent> {
        if line.starts_with('{') {
            Claude.parse(line)
        } else {
            vec![AgentEvent::Text { text: format!("{line}\n") }]
        }
    }
}

pub fn registry(custom: &BTreeMap<String, super::CustomAgent>) -> BTreeMap<String, Arc<dyn Agent>> {
    let mut agents: BTreeMap<String, Arc<dyn Agent>> = BTreeMap::new();
    agents.insert("claude".into(), Arc::new(Claude));
    agents.insert("codex".into(), Arc::new(Codex));
    agents.insert("omp".into(), Arc::new(Omp));
    agents.insert("opencode".into(), Arc::new(OpenCode));
    agents.insert("pi".into(), Arc::new(Pi));
    for (key, config) in custom {
        agents.insert(key.clone(), Arc::new(CommandAgent::new(key.clone(), config)));
    }
    agents
}

fn probe_output(program: &Path, args: &[&str]) -> Result<String, String> {
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|error| error.to_string())?;
    let stdout = child.stdout.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = std::io::Read::read_to_end(&mut pipe, &mut buffer);
            buffer
        })
    });
    let stderr = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = std::io::Read::read_to_end(&mut pipe, &mut buffer);
            buffer
        })
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(25)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Err(error) => return Err(error.to_string()),
        }
    };
    let stdout = stdout.and_then(|reader| reader.join().ok()).unwrap_or_default();
    let stderr = stderr.and_then(|reader| reader.join().ok()).unwrap_or_default();
    let Some(status) = status else {
        return Err(format!("{} did not answer within 6s", program.display()));
    };
    if !status.success() {
        let message = String::from_utf8_lossy(&stderr);
        let message = message.trim();
        return Err(if message.is_empty() {
            format!("{} exited with {}", program.display(), status)
        } else {
            message.to_owned()
        });
    }
    String::from_utf8(stdout).map_err(|error| error.to_string())
}

pub(super) struct ModelCache {
    inner: std::sync::Mutex<Option<(std::time::Instant, Vec<ModelOption>)>>,
}

impl ModelCache {
    pub(super) const fn new() -> Self {
        Self { inner: std::sync::Mutex::new(None) }
    }

    pub(super) fn any(&self) -> Option<Vec<ModelOption>> {
        self.inner.lock().ok()?.as_ref().map(|(_, options)| options.clone())
    }

    pub(super) fn fresh(&self) -> Option<Vec<ModelOption>> {
        let guard = self.inner.lock().ok()?;
        let (at, options) = guard.as_ref()?;
        (at.elapsed() < std::time::Duration::from_secs(60)).then(|| options.clone())
    }

    pub(super) fn set(&self, options: &[ModelOption]) {
        if let Ok(mut guard) = self.inner.lock() {
            *guard = Some((std::time::Instant::now(), options.to_vec()));
        }
    }
}
