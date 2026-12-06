use super::{
    Agent, AgentEvent, EffortOption, ModelOption, Permission, Spawn, TurnRequest, supported_effort,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub struct Pi;

static MODELS: super::ModelCache = super::ModelCache::new();

impl Agent for Pi {
    fn key(&self) -> &'static str {
        "pi"
    }

    fn name(&self) -> &'static str {
        "Pi"
    }

    fn installed(&self) -> Option<PathBuf> {
        super::find_on_path("pi")
    }

    fn effort_levels(&self) -> Vec<EffortOption> {
        [
            ("off", "Off"),
            ("minimal", "Minimal"),
            ("low", "Low"),
            ("medium", "Medium"),
            ("high", "High"),
            ("xhigh", "Extra high"),
            ("max", "Max"),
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
        let result = super::probe_output(&program, &["--list-models"]).and_then(|text| {
            let names = store_names();
            let mut options: Vec<ModelOption> = Vec::new();
            for line in text.lines().skip(1) {
                let mut columns = line.split_whitespace();
                let (Some(provider), Some(model)) = (columns.next(), columns.next()) else {
                    continue;
                };
                let id = format!("{provider}/{model}");
                if options.iter().any(|option| option.id == id) {
                    continue;
                }
                let label = names
                    .iter()
                    .find(|(key, _)| key == &id)
                    .map_or_else(|| model.to_owned(), |(_, label)| label.clone());
                options.push(ModelOption { id, label, context: None });
            }
            if options.is_empty() {
                Err("the pi model list is empty".into())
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
        let mut args = vec!["--print".to_owned(), "--mode".to_owned(), "json".to_owned()];
        if let Some(model) = &request.model {
            args.extend(["--model".into(), model.clone()]);
        }
        if let Some(resume) = &request.resume {
            args.extend(["--session".into(), resume.clone()]);
        }
        if request.permission == Permission::Plan {
            args.extend(["--tools".into(), "read,grep,find,ls".into()]);
        }
        if let Some(effort) = supported_effort(&self.effort_levels(), &request.effort) {
            args.extend(["--thinking".into(), effort]);
        }
        args.push("--".into());
        args.push(request.prompt.clone());
        Spawn { program: program.to_path_buf(), args }
    }

    fn prompt_line(&self, _prompt: &str) -> String {
        String::new()
    }

    fn parse(&self, line: &str) -> Vec<AgentEvent> {
        parse_event(line)
    }
}

fn store_names() -> Vec<(String, String)> {
    let dir = std::env::var_os("PI_CODING_AGENT_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".pi/agent")));
    let Some(dir) = dir else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(dir.join("models-store.json")) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for (provider, catalog) in value.as_object().into_iter().flat_map(|map| map.iter()) {
        for model in catalog["models"].as_array().into_iter().flatten() {
            let (Some(id), Some(name)) = (model["id"].as_str(), model["name"].as_str()) else {
                continue;
            };
            names.push((format!("{provider}/{id}"), name.to_owned()));
        }
    }
    names
}

pub(crate) fn parse_event(line: &str) -> Vec<AgentEvent> {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        let shown: String = line.chars().take(200).collect();
        return vec![AgentEvent::Error { message: format!("unparsed output: {shown}") }];
    };
    let mut events = Vec::new();
    match value["type"].as_str() {
        Some("session") => events.push(AgentEvent::Init {
            session: value["id"].as_str().map(str::to_owned),
            model: None,
        }),
        Some("message_update") => {
            let event = &value["assistantMessageEvent"];
            match event["type"].as_str() {
                Some("text_delta") => {
                    if let Some(text) = event["delta"].as_str().filter(|text| !text.is_empty()) {
                        events.push(AgentEvent::Text { text: text.to_owned() });
                    }
                }
                Some("thinking_delta") => {
                    if let Some(text) = event["delta"].as_str().filter(|text| !text.is_empty()) {
                        events.push(AgentEvent::Thinking { text: text.to_owned() });
                    }
                }
                Some("toolcall_end") => {
                    let call = &event["toolCall"];
                    events.push(AgentEvent::ToolUse {
                        call_id: call["id"].as_str().map(str::to_owned),
                        name: call["name"].as_str().unwrap_or("tool").to_owned(),
                        input: call["arguments"].clone(),
                    });
                }
                _ => {}
            }
        }
        Some("tool_execution_end") => events.push(AgentEvent::ToolResult {
            call_id: value["toolCallId"].as_str().map(str::to_owned),
            content: text_content(&value["result"]["content"]),
            is_error: value["isError"].as_bool().unwrap_or(false),
        }),
        Some("turn_end") => {
            let usage = &value["message"]["usage"];
            events.push(AgentEvent::Result {
                text: None,
                session: None,
                cost: usage["cost"]["total"].as_f64(),
                tokens: usage["output"].as_i64(),
                is_error: false,
            });
        }
        Some("error") => {
            let message = value["error"]["message"]
                .as_str()
                .or_else(|| value["message"].as_str())
                .unwrap_or("pi error");
            events.push(AgentEvent::Error { message: message.to_owned() });
        }
        _ => {}
    }
    if events.is_empty() {
        events.push(AgentEvent::Other { raw: value });
    }
    events
}

fn text_content(value: &Value) -> Value {
    let text: String = value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|part| part["text"].as_str())
        .collect();
    if text.is_empty() { value.clone() } else { json!(text) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> TurnRequest {
        TurnRequest {
            prompt: "say pong".into(),
            user_text: None,
            model: Some("opencode-go/claude-haiku-5-5".into()),
            permission: Permission::Plan,
            effort: None,
            resume: Some("session-1".into()),
            cwd: "/work".into(),
            chat: "chat-1".into(),
            turn: "turn-1".into(),
            mcp_config: None,
            environment: Vec::new(),
            context: None,
        }
    }

    #[test]
    fn builds_the_print_command_with_model_session_and_read_only_tools() {
        let args = Pi.spawn(Path::new("/bin/pi"), &request()).args;
        assert_eq!(args[0], "--print");
        assert_eq!(args[1], "--mode");
        assert_eq!(args[2], "json");
        assert!(args.windows(2).any(|pair| pair == ["--model", "opencode-go/claude-haiku-5-5"]));
        assert!(args.windows(2).any(|pair| pair == ["--session", "session-1"]));
        assert!(args.windows(2).any(|pair| pair == ["--tools", "read,grep,find,ls"]));
        assert_eq!(args[args.len() - 1], "say pong");
        assert!(Pi.closes_stdin_after_prompt());
    }

    #[test]
    fn parses_text_thinking_tools_and_usage() {
        let lines = [
            r#"{"type":"session","id":"session-1"}"#,
            r#"{"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","delta":"think"}}"#,
            r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"pong"}}"#,
            r#"{"type":"message_update","assistantMessageEvent":{"type":"toolcall_end","toolCall":{"id":"call_1","name":"bash","arguments":{"command":"echo hi"}}}}"#,
            r#"{"type":"tool_execution_end","toolCallId":"call_1","toolName":"bash","result":{"content":[{"type":"text","text":"hi\n"}]},"isError":false}"#,
            r#"{"type":"turn_end","message":{"usage":{"output":2,"cost":{"total":0.5}}}}"#,
        ];
        let events: Vec<AgentEvent> = lines.into_iter().flat_map(|line| Pi.parse(line)).collect();
        assert!(events.contains(&AgentEvent::Init { session: Some("session-1".into()), model: None }));
        assert!(events.contains(&AgentEvent::Thinking { text: "think".into() }));
        assert!(events.contains(&AgentEvent::Text { text: "pong".into() }));
        assert!(events.contains(&AgentEvent::ToolUse { call_id: Some("call_1".into()), name: "bash".into(), input: json!({"command":"echo hi"}) }));
        assert!(events.contains(&AgentEvent::ToolResult { call_id: Some("call_1".into()), content: json!("hi\n"), is_error: false }));
        assert!(events.iter().any(|event| matches!(event, AgentEvent::Result { cost: Some(_), tokens: Some(2), .. })));
    }

    #[test]
    fn passes_supported_effort_and_ignores_unknown_levels() {
        let args = Pi.spawn(Path::new("/bin/pi"), &TurnRequest { effort: Some("high".into()), ..request() }).args;
        assert!(args.windows(2).any(|pair| pair == ["--thinking", "high"]));
        let args = Pi.spawn(Path::new("/bin/pi"), &TurnRequest { effort: Some("auto".into()), ..request() }).args;
        assert!(!args.iter().any(|arg| arg == "--thinking"));
    }
}
