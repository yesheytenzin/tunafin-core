use super::{Agent, AgentEvent, ModelOption, Permission, Spawn, TurnRequest};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub struct OpenCode;

static MODELS: super::ModelCache = super::ModelCache::new();

impl Agent for OpenCode {
    fn key(&self) -> &'static str {
        "opencode"
    }

    fn name(&self) -> &'static str {
        "OpenCode"
    }

    fn installed(&self) -> Option<PathBuf> {
        super::find_on_path("opencode")
    }

    fn models(&self) -> Vec<String> {
        Vec::new()
    }

    fn model_options(&self) -> Vec<ModelOption> {
        MODELS.any().unwrap_or_default()
    }

    fn probes_models(&self) -> bool {
        true
    }

    fn probe_models(&self) -> Option<Result<Vec<ModelOption>, String>> {
        if let Some(options) = MODELS.fresh() {
            return Some(Ok(options));
        }
        let program = self.installed()?;
        let result = super::probe_output(&program, &["models"]).and_then(|text| {
            let mut options: Vec<ModelOption> = Vec::new();
            for line in text.lines() {
                let id = line.trim();
                if id.is_empty() || !id.contains('/') || options.iter().any(|option| option.id == id) {
                    continue;
                }
                options.push(ModelOption { id: id.to_owned(), label: id.to_owned(), context: None });
            }
            if options.is_empty() {
                Err("the opencode model list is empty".into())
            } else {
                Ok(options)
            }
        });
        if let Ok(options) = &result {
            MODELS.set(options);
        }
        Some(result)
    }

    fn supports_resume(&self, _from_model: Option<&str>, _to_model: Option<&str>) -> bool {
        true
    }

    fn closes_stdin_after_prompt(&self) -> bool {
        true
    }

    fn spawn(&self, program: &Path, request: &TurnRequest) -> Spawn {
        let mut args = vec!["run".to_owned(), "--format".to_owned(), "json".to_owned()];
        if let Some(model) = &request.model {
            args.extend(["--model".into(), model.clone()]);
        }
        if let Some(resume) = &request.resume {
            args.extend(["--session".into(), resume.clone()]);
        }
        if matches!(request.permission, Permission::AcceptEdits | Permission::Bypass) {
            args.push("--auto".into());
        }
        args.push("--".into());
        args.push(request.prompt.clone());
        Spawn { program: program.to_path_buf(), args }
    }

    fn prompt_line(&self, _prompt: &str) -> String {
        String::new()
    }

    fn parse(&self, line: &str) -> Vec<AgentEvent> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            let shown: String = line.chars().take(200).collect();
            return vec![AgentEvent::Error { message: format!("unparsed output: {shown}") }];
        };
        let mut events = Vec::new();
        if value["type"] == "step_start"
            && let Some(session) = value["sessionID"].as_str()
        {
            events.push(AgentEvent::Init { session: Some(session.to_owned()), model: None });
        }
        match value["type"].as_str() {
            Some("text") => {
                if let Some(text) = value["part"]["text"].as_str().filter(|text| !text.is_empty()) {
                    events.push(AgentEvent::Text { text: text.to_owned() });
                }
            }
            Some("reasoning") => {
                if let Some(text) = value["part"]["text"].as_str().filter(|text| !text.is_empty()) {
                    events.push(AgentEvent::Thinking { text: text.to_owned() });
                }
            }
            Some("tool_use") => {
                let part = &value["part"];
                let call_id = part["id"].as_str().map(str::to_owned);
                let name = part["tool"].as_str().unwrap_or("tool").to_owned();
                let state = &part["state"];
                let error = state["status"].as_str() == Some("error");
                events.push(AgentEvent::ToolUse { call_id: call_id.clone(), name, input: state["input"].clone() });
                if state["status"].as_str().is_some_and(|status| status == "completed" || status == "error") {
                    events.push(AgentEvent::ToolResult { call_id, content: state["output"].clone(), is_error: error });
                }
            }
            Some("step_finish") => {
                let part = &value["part"];
                let cost = part["cost"].as_f64();
                let tokens = part["tokens"]["output"].as_i64();
                if cost.is_some() || tokens.is_some() {
                    events.push(AgentEvent::Result { text: None, session: None, cost, tokens, is_error: false });
                }
            }
            Some("error") => {
                let message = value["error"]["message"]
                    .as_str()
                    .or_else(|| value["message"].as_str())
                    .unwrap_or("opencode error");
                events.push(AgentEvent::Error { message: message.to_owned() });
            }
            _ => {}
        }
        if events.is_empty() {
            events.push(AgentEvent::Other { raw: value });
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn request() -> TurnRequest {
        TurnRequest {
            prompt: "say pong".into(),
            user_text: None,
            model: Some("opencode-go/claude-haiku-5-5".into()),
            permission: Permission::Bypass,
            effort: None,
            resume: Some("ses_1".into()),
            cwd: "/work".into(),
            chat: "chat-1".into(),
            turn: "turn-1".into(),
            mcp_config: None,
            environment: Vec::new(),
            context: None,
        }
    }

    #[test]
    fn builds_the_run_command_with_model_session_and_auto() {
        let args = OpenCode.spawn(Path::new("/bin/opencode"), &request()).args;
        assert_eq!(&args[0..3], ["run", "--format", "json"]);
        assert!(args.windows(2).any(|pair| pair == ["--model", "opencode-go/claude-haiku-5-5"]));
        assert!(args.windows(2).any(|pair| pair == ["--session", "ses_1"]));
        assert!(args.contains(&"--auto".to_owned()));
        assert!(args.contains(&"--".to_owned()));
        assert_eq!(args.last().unwrap(), "say pong");
        assert!(OpenCode.closes_stdin_after_prompt());
    }

    #[test]
    fn parses_text_tool_and_step_events() {
        let lines = [
            r#"{"type":"step_start","sessionID":"ses_1","part":{"type":"step-start"}}"#,
            r#"{"type":"text","sessionID":"ses_1","part":{"type":"text","text":"pong"}}"#,
            r#"{"type":"tool_use","sessionID":"ses_1","part":{"id":"call_1","type":"tool","tool":"shell","state":{"status":"completed","input":{"command":"echo hi"},"output":"hi\n"}}}"#,
            r#"{"type":"step_finish","sessionID":"ses_1","part":{"type":"step-finish","cost":0.5,"tokens":{"output":2}}}"#,
        ];
        let events: Vec<AgentEvent> = lines.into_iter().flat_map(|line| OpenCode.parse(line)).collect();
        assert!(events.contains(&AgentEvent::Init { session: Some("ses_1".into()), model: None }));
        assert!(events.contains(&AgentEvent::Text { text: "pong".into() }));
        assert!(events.contains(&AgentEvent::ToolUse { call_id: Some("call_1".into()), name: "shell".into(), input: json!({"command":"echo hi"}) }));
        assert!(events.contains(&AgentEvent::ToolResult { call_id: Some("call_1".into()), content: json!("hi\n"), is_error: false }));
        assert!(events.iter().any(|event| matches!(event, AgentEvent::Result { cost: Some(_), tokens: Some(2), .. })));
    }

    #[test]
    fn reports_no_effort_levels() {
        assert!(OpenCode.effort_levels().is_empty());
        let args = OpenCode.spawn(Path::new("/bin/opencode"), &TurnRequest { effort: Some("high".into()), ..request() }).args;
        assert!(!args.iter().any(|arg| arg.contains("effort") || arg.contains("thinking")));
    }
}
