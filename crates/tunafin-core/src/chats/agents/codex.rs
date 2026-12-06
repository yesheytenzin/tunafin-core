use super::{
    Agent, AgentEvent, EffortOption, ModelOption, Permission, Spawn, TurnRequest, supported_effort,
};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub struct Codex;

static MODELS: super::ModelCache = super::ModelCache::new();

impl Agent for Codex {
    fn key(&self) -> &'static str {
        "codex"
    }

    fn name(&self) -> &'static str {
        "Codex"
    }

    fn installed(&self) -> Option<PathBuf> {
        super::find_on_path("codex")
    }

    fn effort_levels(&self) -> Vec<EffortOption> {
        [
            ("minimal", "Minimal"),
            ("low", "Low"),
            ("medium", "Medium"),
            ("high", "High"),
            ("xhigh", "Extra high"),
        ]
        .into_iter()
        .map(|(id, label)| EffortOption { id: id.into(), label: label.into() })
        .collect()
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
        let result = super::probe_output(&program, &["debug", "models"]).and_then(|text| {
            let value: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
            let options: Vec<ModelOption> = value["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|model| model["visibility"].as_str().map_or(true, |visibility| visibility == "list"))
                .filter_map(|model| {
                    let id = model["slug"].as_str()?;
                    Some(ModelOption {
                        id: id.to_owned(),
                        label: model["display_name"].as_str().unwrap_or(id).to_owned(),
                        context: None,
                    })
                })
                .collect();
            if options.is_empty() {
                Err("the codex model catalog is empty".into())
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
        let mut args = vec!["exec".to_owned()];
        if let Some(resume) = &request.resume {
            args.push("resume".to_owned());
            args.push(resume.clone());
        }
        args.extend(["--json".into(), "--skip-git-repo-check".into(), "--color".into(), "never".into()]);
        match request.permission {
            Permission::Bypass => args.push("--dangerously-bypass-approvals-and-sandbox".into()),
            Permission::AcceptEdits => args.extend(["-s".into(), "workspace-write".into()]),
            Permission::Ask | Permission::Plan => args.extend(["-s".into(), "read-only".into()]),
        }
        if let Some(model) = &request.model {
            args.extend(["-m".into(), model.clone()]);
        }
        if let Some(effort) = supported_effort(&self.effort_levels(), &request.effort) {
            args.extend(["-c".into(), format!("model_reasoning_effort=\"{effort}\"")]);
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
        match value["type"].as_str() {
            Some("thread.started") => events.push(AgentEvent::Init {
                session: value["thread_id"].as_str().map(str::to_owned),
                model: None,
            }),
            Some("item.started") | Some("item.updated") | Some("item.completed") => {
                item(&value["item"], value["type"] == "item.completed", &mut events);
            }
            Some("turn.completed") => events.push(AgentEvent::Result {
                text: None,
                session: None,
                cost: None,
                tokens: value["usage"]["output_tokens"].as_i64(),
                is_error: false,
            }),
            Some("turn.failed") => {
                let message = value["error"]["message"]
                    .as_str()
                    .or_else(|| value["message"].as_str())
                    .unwrap_or("the turn failed");
                events.push(AgentEvent::Error { message: message.to_owned() });
            }
            Some("error") => {
                let message = value["message"].as_str().unwrap_or("codex error");
                if message.contains("Reconnecting...") || message.contains("Falling back from") {
                    events.push(AgentEvent::Other { raw: value });
                } else {
                    events.push(AgentEvent::Error { message: message.to_owned() });
                }
            }
            _ => events.push(AgentEvent::Other { raw: value }),
        }
        events
    }
}

fn item(value: &Value, completed: bool, events: &mut Vec<AgentEvent>) {
    let call_id = value["id"].as_str().map(str::to_owned);
    match value["type"].as_str() {
        Some("agent_message") if completed => {
            if let Some(text) = value["text"].as_str().filter(|text| !text.is_empty()) {
                events.push(AgentEvent::Text { text: text.to_owned() });
            }
        }
        Some("reasoning") if completed => {
            if let Some(text) = value["text"].as_str().filter(|text| !text.is_empty()) {
                events.push(AgentEvent::Thinking { text: text.to_owned() });
            }
        }
        Some("command_execution") if completed => {
            events.push(AgentEvent::ToolResult {
                call_id,
                content: value["aggregated_output"].clone(),
                is_error: value["status"].as_str() == Some("failed") || value["exit_code"].as_i64().is_some_and(|code| code != 0),
            });
        }
        Some("command_execution") => events.push(AgentEvent::ToolUse {
            call_id,
            name: "command".into(),
            input: value["command"].clone(),
        }),
        Some("mcp_tool_call") if completed => events.push(AgentEvent::ToolResult {
            call_id,
            content: value["result"].clone(),
            is_error: value["error"].is_string(),
        }),
        Some("mcp_tool_call") => events.push(AgentEvent::ToolUse {
            call_id,
            name: value["tool"].as_str().unwrap_or("mcp").to_owned(),
            input: value["arguments"].clone(),
        }),
        Some("file_change") if completed => events.push(AgentEvent::ToolResult {
            call_id,
            content: value["changes"].clone(),
            is_error: value["status"].as_str() == Some("failed"),
        }),
        Some("web_search") if completed => events.push(AgentEvent::ToolResult {
            call_id,
            content: value["query"].clone(),
            is_error: false,
        }),
        Some("error") => {
            if let Some(message) = value["message"].as_str() {
                events.push(AgentEvent::Error { message: message.to_owned() });
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> TurnRequest {
        TurnRequest {
            prompt: "say pong".into(),
            user_text: None,
            model: Some("gpt-6.2-sol".into()),
            permission: Permission::AcceptEdits,
            effort: None,
            resume: Some("thread-1".into()),
            cwd: "/work".into(),
            chat: "chat-1".into(),
            turn: "turn-1".into(),
            mcp_config: None,
            environment: Vec::new(),
            context: None,
        }
    }

    #[test]
    fn builds_the_exec_command_with_model_resume_and_permission() {
        let args = Codex.spawn(Path::new("/bin/codex"), &request()).args;
        assert_eq!(args[0], "exec");
        assert_eq!(&args[1..3], ["resume", "thread-1"]);
        assert!(args.windows(2).any(|pair| pair == ["--json", "--skip-git-repo-check"]));
        assert!(args.windows(2).any(|pair| pair == ["-m", "gpt-6.2-sol"]));
        assert!(args.windows(2).any(|pair| pair == ["-s", "workspace-write"]));
        assert_eq!(args[args.len() - 2], "--");
        assert_eq!(args[args.len() - 1], "say pong");
        assert!(Codex.closes_stdin_after_prompt());
        assert_eq!(Codex.prompt_line("say pong"), "");
    }

    #[test]
    fn parses_the_json_events() {
        let lines = [
            r#"{"type":"thread.started","thread_id":"thread-1"}"#,
            r#"{"type":"item.completed","item":{"id":"item_1","type":"agent_message","text":"pong"}}"#,
            r#"{"type":"item.started","item":{"id":"item_2","type":"command_execution","command":"echo hi"}}"#,
            r#"{"type":"item.completed","item":{"id":"item_2","type":"command_execution","command":"echo hi","aggregated_output":"hi\n","exit_code":0,"status":"completed"}}"#,
            r#"{"type":"turn.completed","usage":{"output_tokens":2}}"#,
        ];
        let events: Vec<AgentEvent> = lines.into_iter().flat_map(|line| Codex.parse(line)).collect();
        assert!(events.contains(&AgentEvent::Init { session: Some("thread-1".into()), model: None }));
        assert!(events.contains(&AgentEvent::Text { text: "pong".into() }));
        assert!(events.iter().any(|event| matches!(event, AgentEvent::ToolUse { name, .. } if name == "command")));
        assert!(events.iter().any(|event| matches!(event, AgentEvent::ToolResult { content, is_error: false, .. } if content == "hi\n")));
        assert!(events.iter().any(|event| matches!(event, AgentEvent::Result { tokens: Some(2), .. })));
    }

    #[test]
    fn reconnects_do_not_fail_the_turn() {
        assert!(matches!(
            Codex.parse(r#"{"type":"error","message":"Reconnecting... 1/5"}"#).as_slice(),
            [AgentEvent::Other { .. }]
        ));
        assert!(matches!(
            Codex.parse(r#"{"type":"error","message":"unexpected status 401"}"#).as_slice(),
            [AgentEvent::Error { .. }]
        ));
    }

    #[test]
    fn passes_supported_effort_as_config_and_ignores_unknown_levels() {
        let args = Codex.spawn(Path::new("/bin/codex"), &TurnRequest { effort: Some("xhigh".into()), ..request() }).args;
        assert!(args.windows(2).any(|pair| pair == ["-c", "model_reasoning_effort=\"xhigh\""]));
        let args = Codex.spawn(Path::new("/bin/codex"), &TurnRequest { effort: Some("off".into()), ..request() }).args;
        assert!(!args.iter().any(|arg| arg.contains("model_reasoning_effort")));
    }
}
