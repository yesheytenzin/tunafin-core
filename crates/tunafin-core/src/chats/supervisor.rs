use super::agents::{Agent, AgentEvent, TurnRequest};
use super::store::{Message, NewSession, Part, Session, Store, Turn};
use anyhow::{anyhow, Result};
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const DEFAULT_TURN_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_LINE: usize = 1 << 20;
const FLUSH_EVENTS: usize = 32;
const FLUSH_INTERVAL: Duration = Duration::from_millis(250);
const POLL: Duration = Duration::from_millis(25);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    Failed,
    Interrupted,
}

pub struct FinishedTurn {
    pub turn: Turn,
    pub session: Session,
    pub message: Option<Message>,
    pub outcome: Outcome,
    pub had_events: bool,
    pub resume_failed: bool,
}

pub struct TurnControl {
    pub cancel: Arc<AtomicBool>,
    pub steer: mpsc::Receiver<String>,
    pub started: mpsc::Sender<u32>,
}

pub struct Supervisor {
    store: Store,
}

impl Supervisor {
    pub fn new(store: Store) -> Self {
        Self { store }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn run(
        &self,
        agent: &dyn Agent,
        chat: &str,
        turn: &Turn,
        request: &TurnRequest,
        timeout: Duration,
        control: &mut TurnControl,
    ) -> Result<FinishedTurn> {
        let program = agent.installed().ok_or_else(|| anyhow!("{} is not installed", agent.key()))?;
        if let Some(text) = request.user_text.as_deref().filter(|text| !text.is_empty()) {
            self.store.add_message(&turn.id, "user", &[Part::Text { text: text.to_owned() }], "complete")?;
        }
        let mut message = self.store.add_message(&turn.id, "assistant", &[], "streaming")?;
        let spawn = agent.spawn(&program, request);

        let mut command = Command::new(&spawn.program);
        command
            .args(&spawn.args)
            .current_dir(&request.cwd)
            .envs(request.environment.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                let _ = self.store.delete_message(&message.id);
                return Err(error.into());
            }
        };
        let session = match self.store.start_session(NewSession {
            chat,
            turn: Some(&turn.id),
            agent: agent.key(),
            model: request.model.as_deref(),
            argv: &spawn.args,
            cwd: request.cwd.to_str().unwrap_or_default(),
            pid: Some(child.id()),
            context: request.context.as_ref(),
        }) {
            Ok(session) => session,
            Err(error) => {
                stop_child(&mut child);
                let _ = self.store.delete_message(&message.id);
                return Err(error);
            }
        };
        let _ = control.started.send(child.id());

        let mut stdin = child.stdin.take();
        if let Some(stdin) = stdin.as_mut() {
            let line = agent.prompt_line(&request.prompt);
            if !line.is_empty() {
                let _ = write_line(stdin, &line);
            }
        }
        if agent.closes_stdin_after_prompt() {
            stdin = None;
        }

        let (tx, rx) = mpsc::channel();
        if let Some(stdout) = child.stdout.take() {
            let tx = tx.clone();
            std::thread::spawn(move || read_pipe(stdout, false, tx));
        }
        if let Some(stderr) = child.stderr.take() {
            std::thread::spawn(move || read_pipe(stderr, true, tx));
        }

        let mut collected = Collected::default();
        let mut pending: Vec<(String, Value)> = Vec::new();
        let deadline = Instant::now() + timeout;
        let mut last_flush = Instant::now();
        let mut dirty = false;
        let mut exit = None;
        let mut cancelled = false;
        let mut timed_out = false;
        let mut overflow = false;

        loop {
            while let Ok(text) = control.steer.try_recv() {
                if let Some(stdin) = stdin.as_mut() {
                    let line = agent.prompt_line(&text);
                    if !line.is_empty() {
                        let _ = write_line(stdin, &line);
                    }
                }
                self.store.add_message(&turn.id, "user", &[Part::Text { text: text.clone() }], "complete")?;
                pending.push(("steer".into(), serde_json::json!({ "text": text })));
            }
            let received = rx.recv_timeout(POLL);
            match received {
                Ok(ReadMsg::Line(line)) => {
                    collected.parse(agent, &line);
                    dirty = true;
                }
                Ok(ReadMsg::Stderr(line)) => {
                    collected.push(AgentEvent::Stderr { line });
                    dirty = true;
                }
                Ok(ReadMsg::TooLong(stderr)) => {
                    collected.push(AgentEvent::Error {
                        message: format!("a {} line exceeded {MAX_LINE} bytes", pipe_name(stderr)),
                    });
                    overflow = true;
                    break;
                }
                Ok(ReadMsg::Unreadable(stderr)) => {
                    collected.push(AgentEvent::Error { message: format!("a {} line was not UTF-8", pipe_name(stderr)) });
                    dirty = true;
                }
                Err(mpsc::RecvTimeoutError::Timeout) | Err(mpsc::RecvTimeoutError::Disconnected) => {}
            }
            collected.drain_events(&mut pending);
            if pending.len() >= FLUSH_EVENTS || last_flush.elapsed() >= FLUSH_INTERVAL {
                flush_message(&self.store, &message.id, &collected, &mut dirty, "streaming")?;
                flush(&self.store, &session.id, &mut pending)?;
                last_flush = Instant::now();
            }
            if let Some(status) = child.try_wait()? {
                exit = Some(status);
                break;
            }
            if control.cancel.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }
            if Instant::now() >= deadline {
                timed_out = true;
                break;
            }
        }

        if exit.is_none() {
            stop_child(&mut child);
        }
        let drain_until = Instant::now() + Duration::from_secs(1);
        while Instant::now() < drain_until {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(ReadMsg::Line(line)) => collected.parse(agent, &line),
                Ok(ReadMsg::Stderr(line)) => collected.push(AgentEvent::Stderr { line }),
                Ok(ReadMsg::TooLong(stderr)) => {
                    collected.push(AgentEvent::Error {
                        message: format!("a {} line exceeded {MAX_LINE} bytes", pipe_name(stderr)),
                    });
                    overflow = true;
                }
                Ok(ReadMsg::Unreadable(stderr)) => {
                    collected.push(AgentEvent::Error { message: format!("a {} line was not UTF-8", pipe_name(stderr)) });
                }
                Err(mpsc::RecvTimeoutError::Disconnected) | Err(mpsc::RecvTimeoutError::Timeout) => break,
            }
        }
        let had_events = collected.had_events;
        collected.drain_events(&mut pending);

        let outcome = if timed_out || cancelled {
            Outcome::Interrupted
        } else if overflow || collected.is_error || exit.as_ref().is_some_and(|status| !status.success()) {
            Outcome::Failed
        } else {
            Outcome::Done
        };
        let state = match outcome {
            Outcome::Done => "done",
            Outcome::Failed => "failed",
            Outcome::Interrupted => "interrupted",
        };
        let status = match outcome {
            Outcome::Done => "complete",
            Outcome::Failed => "error",
            Outcome::Interrupted => "interrupted",
        };
        if collected.parts.is_empty()
            && outcome == Outcome::Failed
        {
            collected.parts.push(Part::Error {
                message: exit
                    .as_ref()
                    .map_or_else(|| "the agent stopped".into(), |status| format!("the agent exited with {status}")),
            });
        }
        let message = if collected.parts.is_empty() {
            self.store.delete_message(&message.id)?;
            None
        } else {
            self.store.update_message(&message.id, &collected.parts, collected.tokens, collected.cost, status)?;
            message.parts = collected.parts.clone();
            message.status = status.into();
            message.tokens = collected.tokens;
            message.cost = collected.cost;
            Some(message)
        };
        if let Some(token) = &collected.resume {
            self.store.set_resume_token(&session.id, token)?;
        }
        let error = if outcome == Outcome::Failed {
            collected
                .error
                .clone()
                .or_else(|| exit.as_ref().map(|status| format!("the agent exited with {status}")))
        } else {
            None
        };
        self.store.end_session(&session.id, state, error.as_deref())?;
        collected.events.push((
            "outcome".into(),
            serde_json::json!({ "outcome": state, "state": state }),
        ));
        collected.drain_events(&mut pending);
        flush(&self.store, &session.id, &mut pending)?;
        let session = self.store.session(&session.id)?.unwrap_or(session);
        let resume_failed = request.resume.is_some() && !had_events && outcome == Outcome::Failed;
        Ok(FinishedTurn { turn: turn.clone(), session, message, outcome, had_events, resume_failed })
    }
}

#[derive(Default)]
struct Collected {
    parts: Vec<Part>,
    events: Vec<(String, Value)>,
    resume: Option<String>,
    cost: Option<f64>,
    tokens: Option<i64>,
    is_error: bool,
    had_events: bool,
    error: Option<String>,
}

impl Collected {
    fn parse(&mut self, agent: &dyn Agent, line: &str) {
        for event in agent.parse(line) {
            self.had_events = true;
            self.push(event);
        }
    }

    fn push(&mut self, event: AgentEvent) {
        match &event {
            AgentEvent::Init { session, .. } => {
                if self.resume.is_none() {
                    self.resume = session.clone();
                }
            }
            AgentEvent::Text { text } => self.append_text(text),
            AgentEvent::Thinking { text } => self.append_thinking(text),
            AgentEvent::ToolUse { call_id, name, input } => self.parts.push(Part::Tool {
                name: name.clone(),
                call_id: call_id.clone(),
                input: input.clone(),
                output: None,
                status: "running".into(),
            }),
            AgentEvent::ToolResult { call_id, content, is_error } => {
                let found = self.parts.iter_mut().rev().find_map(|part| match part {
                    Part::Tool { call_id: id, output, status, .. } if id == call_id => Some((output, status)),
                    _ => None,
                });
                match found {
                    Some((output, status)) => {
                        *output = Some(content.clone());
                        *status = if *is_error { "error".into() } else { "done".into() };
                    }
                    None => self.parts.push(Part::Tool {
                        name: "tool".into(),
                        call_id: call_id.clone(),
                        input: Value::Null,
                        output: Some(content.clone()),
                        status: if *is_error { "error".into() } else { "done".into() },
                    }),
                }
            }
            AgentEvent::Result { text, session, cost, tokens, is_error } => {
                if self.resume.is_none() {
                    self.resume = session.clone();
                }
                self.cost = self.cost.or(*cost);
                self.tokens = self.tokens.or(*tokens);
                self.is_error |= *is_error;
                if let Some(text) = text
                    && !text.is_empty()
                    && !self.parts.iter().any(|part| matches!(part, Part::Text { .. }))
                {
                    self.parts.push(Part::Text { text: text.clone() });
                }
            }
            AgentEvent::Error { message } => {
                self.is_error = true;
                self.error = Some(message.clone());
            }
            AgentEvent::Stderr { .. } | AgentEvent::Other { .. } => {}
        }
        self.events.push((event.kind().to_owned(), serde_json::to_value(&event).unwrap_or(Value::Null)));
    }

    fn append_text(&mut self, text: &str) {
        if let Some(Part::Text { text: last }) = self.parts.last_mut() {
            last.push_str(text);
        } else {
            self.parts.push(Part::Text { text: text.to_owned() });
        }
    }

    fn append_thinking(&mut self, text: &str) {
        if let Some(Part::Thinking { text: last }) = self.parts.last_mut() {
            last.push_str(text);
        } else {
            self.parts.push(Part::Thinking { text: text.to_owned() });
        }
    }

    fn drain_events(&mut self, pending: &mut Vec<(String, Value)>) {
        pending.append(&mut self.events);
    }
}

enum ReadMsg {
    Line(String),
    Stderr(String),
    TooLong(bool),
    Unreadable(bool),
}

fn pipe_name(stderr: bool) -> &'static str {
    if stderr { "stderr" } else { "stdout" }
}

fn read_pipe<R: std::io::Read>(pipe: R, stderr: bool, tx: mpsc::Sender<ReadMsg>) {
    let mut reader = BufReader::new(pipe);
    loop {
        let mut line = Vec::new();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        while line.last().is_some_and(|byte| *byte == b'\n' || *byte == b'\r') {
            line.pop();
        }
        if line.len() > MAX_LINE {
            let _ = tx.send(ReadMsg::TooLong(stderr));
            break;
        }
        let message = match String::from_utf8(line) {
            Ok(text) if stderr => ReadMsg::Stderr(text),
            Ok(text) => ReadMsg::Line(text),
            Err(_) => ReadMsg::Unreadable(stderr),
        };
        if tx.send(message).is_err() {
            break;
        }
    }
}

fn write_line(stdin: &mut impl Write, line: &str) -> bool {
    if stdin.write_all(line.as_bytes()).is_err() {
        return false;
    }
    if !line.ends_with('\n') && stdin.write_all(b"\n").is_err() {
        return false;
    }
    stdin.flush().is_ok()
}

fn flush_message(
    store: &Store,
    message: &str,
    collected: &Collected,
    dirty: &mut bool,
    status: &str,
) -> Result<()> {
    if !*dirty {
        return Ok(());
    }
    store.update_message(message, &collected.parts, collected.tokens, collected.cost, status)?;
    *dirty = false;
    Ok(())
}

fn flush(store: &Store, session: &str, pending: &mut Vec<(String, Value)>) -> Result<()> {
    if pending.is_empty() {
        return Ok(());
    }
    let batch = std::mem::take(pending);
    store.append_events(session, &batch)?;
    Ok(())
}

#[cfg(unix)]
fn stop_child(child: &mut Child) {
    if child.try_wait().ok().flatten().is_some() {
        return;
    }
    let pid = child.id() as i32;
    unsafe { libc::killpg(pid, libc::SIGTERM) };
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if child.try_wait().ok().flatten().is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    unsafe { libc::killpg(pid, libc::SIGKILL) };
    let _ = child.wait();
}

#[cfg(windows)]
fn stop_child(child: &mut Child) {
    if child.try_wait().ok().flatten().is_some() {
        return;
    }
    let pid = child.id().to_string();
    let _ = Command::new("taskkill").args(["/PID", &pid, "/T", "/F"]).status();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::super::agents::Claude;
    use super::*;
    use crate::chats::store::NewChat;
    use std::path::PathBuf;

    fn store_with_chat() -> (Store, String) {
        let store = Store::open_in_memory().unwrap();
        let chat = store
            .create_chat(NewChat {
                space: "space",
                machine: None,
                title: "test",
                agent: "fake",
                model: None,
                permission: None,
                effort: None,
                cwd: "/work",
            })
            .unwrap();
        (store, chat.id)
    }

    #[cfg(unix)]
    struct Fake {
        script: String,
    }

    #[cfg(unix)]
    impl Agent for Fake {
        fn key(&self) -> &str {
            "fake"
        }
        fn name(&self) -> &str {
            "Fake"
        }
        fn installed(&self) -> Option<PathBuf> {
            Some("/bin/sh".into())
        }
        fn models(&self) -> Vec<String> {
            Vec::new()
        }
        fn spawn(&self, program: &std::path::Path, _request: &TurnRequest) -> super::super::agents::Spawn {
            super::super::agents::Spawn { program: program.to_path_buf(), args: vec!["-c".into(), self.script.clone()] }
        }
        fn prompt_line(&self, prompt: &str) -> String {
            format!("{prompt}\n")
        }
        fn parse(&self, line: &str) -> Vec<AgentEvent> {
            Claude.parse(line)
        }
    }

    #[cfg(unix)]
    fn request() -> TurnRequest {
        TurnRequest {
            prompt: "say pong".into(),
            user_text: None,
            model: Some("opus".into()),
            permission: super::super::agents::Permission::Ask,
            effort: None,
            resume: None,
            cwd: std::env::temp_dir(),
            chat: String::new(),
            turn: String::new(),
            mcp_config: None,
            environment: Vec::new(),
            context: None,
        }
    }

    #[cfg(unix)]
    fn control() -> (TurnControl, mpsc::Sender<String>, mpsc::Receiver<u32>) {
        let (_steer, steer) = mpsc::channel();
        let (started, started_rx) = mpsc::channel();
        (
            TurnControl { cancel: Arc::new(AtomicBool::new(false)), steer, started },
            _steer,
            started_rx,
        )
    }

    #[cfg(unix)]
    fn turn(store: &Store, chat: &str) -> Turn {
        store.create_turn(chat, "assistant", Some("fake"), None).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn a_streamed_turn_lands_in_sqlite_and_keeps_stderr_as_events() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/chats/agents/claude-stream.jsonl");
        let fake = Fake { script: format!("cat '{}'; echo 'a warning' >&2", fixture.display()) };
        let (store, chat) = store_with_chat();
        let turn = turn(&store, &chat);
        let supervisor = Supervisor::new(store);
        let mut control = control().0;
        let mut request = request();
        request.user_text = Some("say pong".into());
        let done = supervisor.run(&fake, &chat, &turn, &request, Duration::from_secs(5), &mut control).unwrap();
        assert_eq!(done.outcome, Outcome::Done);
        assert!(done.had_events);
        assert!(!done.resume_failed);
        assert_eq!(done.session.state, "done");
        let message = done.message.expect("an assistant message");
        assert!(message.parts.iter().any(|part| matches!(part, Part::Text { text } if text == "pong")));
        assert!(message.parts.iter().any(|part| matches!(
            part,
            Part::Tool { name, output: Some(output), status, .. }
                if name == "Read" && output == "file body" && status == "done"
        )));
        let users = supervisor.store().messages_for_turn(&turn.id).unwrap();
        assert!(users.iter().any(|message| message.role == "user"));
        let events = supervisor.store().events(&done.session.id, 0, 100).unwrap();
        assert!(events.iter().any(|event| event.kind == "stderr"));
        assert!(events.iter().any(|event| event.kind == "text"));
        assert!(events.iter().any(|event| event.kind == "result"));
    }

    #[cfg(unix)]
    #[test]
    fn an_empty_turn_deletes_its_assistant_message() {
        let fake = Fake { script: "true".into() };
        let (store, chat) = store_with_chat();
        let turn = turn(&store, &chat);
        let supervisor = Supervisor::new(store);
        let mut control = control().0;
        let done = supervisor
            .run(&fake, &chat, &turn, &request(), Duration::from_secs(5), &mut control)
            .unwrap();
        assert_eq!(done.outcome, Outcome::Done);
        assert!(done.message.is_none());
        assert!(supervisor.store().messages_for_turn(&turn.id).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn steering_writes_the_line_and_records_the_user_message() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/chats/agents/claude-stream.jsonl");
        let fake = Fake { script: format!("cat '{}'; read _; cat '{}'", fixture.display(), fixture.display()) };
        let (store, chat) = store_with_chat();
        let turn = turn(&store, &chat);
        let supervisor = Supervisor::new(store);
        let (mut control, steer, started) = control();
        steer.send("more".into()).unwrap();
        let mut request = request();
        request.user_text = Some("first".into());
        let done = supervisor.run(&fake, &chat, &turn, &request, Duration::from_secs(5), &mut control).unwrap();
        assert!(started.try_recv().is_ok());
        assert_eq!(done.outcome, Outcome::Done);
        let messages = supervisor.store().messages_for_turn(&turn.id).unwrap();
        let users: Vec<String> = messages
            .iter()
            .filter(|message| message.role == "user")
            .flat_map(|message| message.parts.clone())
            .filter_map(|part| match part {
                Part::Text { text } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(users, ["first", "more"]);
        let events = supervisor.store().events(&done.session.id, 0, 100).unwrap();
        assert!(events.iter().any(|event| event.kind == "steer" && event.payload["text"] == "more"));
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_resume_without_output_is_flagged() {
        let fake = Fake { script: "exit 1".into() };
        let (store, chat) = store_with_chat();
        let turn = turn(&store, &chat);
        let supervisor = Supervisor::new(store);
        let mut control = control().0;
        let mut request = request();
        request.resume = Some("stale".into());
        let done = supervisor
            .run(&fake, &chat, &turn, &request, Duration::from_secs(5), &mut control)
            .unwrap();
        assert_eq!(done.outcome, Outcome::Failed);
        assert!(!done.had_events);
        assert!(done.resume_failed);
        assert!(done.session.error.is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_turn_that_runs_past_its_timeout_is_interrupted() {
        let fake = Fake { script: "sleep 10".into() };
        let (store, chat) = store_with_chat();
        let turn = turn(&store, &chat);
        let supervisor = Supervisor::new(store);
        let mut control = control().0;
        let started = Instant::now();
        let done = supervisor
            .run(&fake, &chat, &turn, &request(), Duration::from_millis(200), &mut control)
            .unwrap();
        assert_eq!(done.outcome, Outcome::Interrupted);
        assert_eq!(done.session.state, "interrupted");
        assert!(done.session.ended.is_some());
        assert!(started.elapsed() < Duration::from_secs(5), "the child died promptly");
    }

    #[cfg(unix)]
    #[test]
    fn an_oversized_line_becomes_an_error_event() {
        let fake = Fake { script: "head -c 1100000 /dev/zero | tr '\\0' x; echo".into() };
        let (store, chat) = store_with_chat();
        let turn = turn(&store, &chat);
        let supervisor = Supervisor::new(store);
        let mut control = control().0;
        let done = supervisor
            .run(&fake, &chat, &turn, &request(), Duration::from_secs(5), &mut control)
            .unwrap();
        assert_eq!(done.outcome, Outcome::Failed);
        assert_eq!(done.session.state, "failed");
        let events = supervisor.store().events(&done.session.id, 0, 10).unwrap();
        assert!(events.iter().any(|event| event.kind == "error"));
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "needs a logged-in claude CLI"]
    fn a_real_claude_turn_streams_into_sqlite() {
        if Claude.installed().is_none() {
            return;
        }
        let (store, chat) = store_with_chat();
        let turn = turn(&store, &chat);
        let supervisor = Supervisor::new(store);
        let mut control = control().0;
        let request = TurnRequest {
            prompt: "Reply with the single word: pong".into(),
            user_text: None,
            model: Some("haiku".into()),
            permission: super::super::agents::Permission::Ask,
            effort: None,
            resume: None,
            cwd: std::env::temp_dir(),
            chat: chat.clone(),
            turn: turn.id.clone(),
            mcp_config: None,
            environment: Vec::new(),
            context: None,
        };
        let done = supervisor.run(&Claude, &chat, &turn, &request, Duration::from_secs(120), &mut control).unwrap();
        assert_eq!(done.outcome, Outcome::Done, "{:?}", done.session);
        let message = done.message.expect("a streamed message");
        assert!(message.parts.iter().any(|part| matches!(part, Part::Text { text } if text.to_lowercase().contains("pong"))));
        assert!(supervisor.store().events(&done.session.id, 0, 100).unwrap().iter().any(|event| event.kind == "result"));
    }
}
