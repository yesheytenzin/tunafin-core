use super::{
    Agent, AgentEvent, EffortOption, ModelOption, Permission, Spawn, TurnRequest, supported_effort,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub struct Claude;

const ALLOWED_TOOLS: &str = "mcp__tunafin__delegate_task,mcp__tunafin__task_status,mcp__tunafin__task_cancel,mcp__tunafin__thread_send,mcp__tunafin__thread_read,mcp__tunafin__thread_list,mcp__tunafin__thread_search,mcp__tunafin__thread_wait,mcp__tunafin__thread_configure";

impl Agent for Claude {
    fn key(&self) -> &'static str {
        "claude"
    }

    fn name(&self) -> &'static str {
        "Claude"
    }

    fn installed(&self) -> Option<PathBuf> {
        find_on_path("claude")
    }

    fn effort_levels(&self) -> Vec<EffortOption> {
        [("low", "Low"), ("medium", "Medium"), ("high", "High"), ("xhigh", "Extra high"), ("max", "Max")]
            .into_iter()
            .map(|(id, label)| EffortOption { id: id.into(), label: label.into() })
            .collect()
    }

    fn models(&self) -> Vec<String> {
        ["fable", "opus", "sonnet", "haiku"].into_iter().map(str::to_owned).collect()
    }

    fn model_options(&self) -> Vec<ModelOption> {
        catalog_models().unwrap_or_else(|| {
            [
                ("fable", "Fable"),
                ("opus", "Opus"),
                ("sonnet", "Sonnet"),
                ("haiku", "Haiku"),
            ]
            .into_iter()
            .map(|(id, label)| ModelOption {
                id: id.into(),
                label: label.into(),
                context: Some(200_000),
            })
            .collect()
        })
    }

    fn supports_resume(&self, _from_model: Option<&str>, _to_model: Option<&str>) -> bool {
        true
    }

    fn supports_steering(&self) -> bool {
        true
    }

    fn spawn(&self, program: &Path, request: &TurnRequest) -> Spawn {
        let mut args = vec![
            "-p".into(),
            "--output-format".into(),
            "stream-json".into(),
            "--input-format".into(),
            "stream-json".into(),
            "--include-partial-messages".into(),
            "--verbose".into(),
        ];
        if let Some(config) = &request.mcp_config {
            args.push("--mcp-config".into());
            args.push(config.to_string_lossy().into_owned());
        }
        args.push("--allowedTools".into());
        args.push(ALLOWED_TOOLS.into());
        if let Some(model) = &request.model {
            args.push("--model".into());
            args.push(model.clone());
        }
        if let Some(resume) = &request.resume {
            args.push("--resume".into());
            args.push(resume.clone());
        }
        if let Some(effort) = supported_effort(&self.effort_levels(), &request.effort) {
            args.push("--effort".into());
            args.push(effort);
        }
        args.push("--permission-mode".into());
        args.push(
            match request.permission {
                Permission::Plan => "plan",
                Permission::Ask => "manual",
                Permission::AcceptEdits => "acceptEdits",
                Permission::Bypass => "bypassPermissions",
            }
            .into(),
        );
        Spawn { program: program.to_path_buf(), args }
    }

    fn prompt_line(&self, prompt: &str) -> String {
        json!({
            "type": "user",
            "message": { "role": "user", "content": [{ "type": "text", "text": prompt }] }
        })
        .to_string()
    }

    fn parse(&self, line: &str) -> Vec<AgentEvent> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            let shown: String = line.chars().take(200).collect();
            return vec![AgentEvent::Error { message: format!("unparsed output: {shown}") }];
        };
        let mut events = Vec::new();
        match value["type"].as_str() {
            Some("system") => {
                if value["subtype"] == "init" {
                    events.push(AgentEvent::Init {
                        session: value["session_id"].as_str().map(str::to_owned),
                        model: value["model"].as_str().map(str::to_owned),
                    });
                }
            }
            Some("stream_event") => {
                let event = &value["event"];
                if event["type"] == "content_block_delta" {
                    let delta = &event["delta"];
                    match delta["type"].as_str() {
                        Some("text_delta") => {
                            if let Some(text) = delta["text"].as_str().filter(|text| !text.is_empty()) {
                                events.push(AgentEvent::Text { text: text.to_owned() });
                            }
                        }
                        Some("thinking_delta") => {
                            if let Some(text) = delta["thinking"].as_str().filter(|text| !text.is_empty()) {
                                events.push(AgentEvent::Thinking { text: text.to_owned() });
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some("assistant") => {
                for block in value["message"]["content"].as_array().into_iter().flatten() {
                    if block["type"] == "tool_use" {
                        events.push(AgentEvent::ToolUse {
                            call_id: block["id"].as_str().map(str::to_owned),
                            name: block["name"].as_str().unwrap_or("tool").to_owned(),
                            input: block["input"].clone(),
                        });
                    }
                }
            }
            Some("user") => {
                for block in value["message"]["content"].as_array().into_iter().flatten() {
                    if block["type"] == "tool_result" {
                        events.push(AgentEvent::ToolResult {
                            call_id: block["tool_use_id"].as_str().map(str::to_owned),
                            content: block["content"].clone(),
                            is_error: block["is_error"].as_bool().unwrap_or(false),
                        });
                    }
                }
            }
            Some("result") => {
                events.push(AgentEvent::Result {
                    text: value["result"].as_str().map(str::to_owned),
                    session: value["session_id"].as_str().map(str::to_owned),
                    cost: value["total_cost_usd"].as_f64(),
                    tokens: value["usage"]["output_tokens"].as_i64(),
                    is_error: value["is_error"].as_bool().unwrap_or(false) || value["subtype"].as_str() != Some("success"),
                });
            }
            Some("rate_limit_event") => {}
            Some(_) => events.push(AgentEvent::Other { raw: value }),
            None => events.push(AgentEvent::Other { raw: value }),
        }
        events
    }
}

fn catalog_models() -> Option<Vec<ModelOption>> {
    let mut roots = Vec::new();
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR") {
        roots.push(PathBuf::from(dir));
    }
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(home).join(".claude"));
    }
    roots.into_iter().find_map(|root| read_catalog(&root.join("cache/model-catalog")))
}

fn read_catalog(dir: &Path) -> Option<Vec<ModelOption>> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .filter_map(|path| {
            let modified = std::fs::metadata(&path).and_then(|meta| meta.modified()).ok()?;
            Some((modified, path))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files.into_iter().find_map(|(_, path)| {
        let value: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
        let models: Vec<ModelOption> = value["catalog"]["config"]["models"]
            .as_array()?
            .iter()
            .filter_map(|model| {
                let id = model["id"].as_str()?;
                Some(ModelOption {
                    id: id.to_owned(),
                    label: model["name"].as_str().unwrap_or(id).to_owned(),
                    context: None,
                })
            })
            .collect();
        (!models.is_empty()).then_some(models)
    })
}

pub(crate) fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let extensions: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".into())
            .split(';')
            .map(str::to_ascii_lowercase)
            .collect()
    } else {
        vec![String::new()]
    };
    for folder in std::env::split_paths(&path) {
        for extension in &extensions {
            let candidate = folder.join(format!("{name}{extension}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const STREAM: &str = include_str!("claude-stream.jsonl");

    fn parsed() -> Vec<AgentEvent> {
        STREAM.lines().flat_map(|line| Claude.parse(line)).collect()
    }

    #[test]
    fn parses_a_recorded_stream_without_duplicating_the_text() {
        let events = parsed();
        assert!(events.contains(&AgentEvent::Init {
            session: Some("session-1".into()),
            model: Some("claude-haiku".into())
        }));
        let text: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, ["po", "ng"]);
        assert!(events.iter().any(|event| matches!(event, AgentEvent::Thinking { text } if text == "Need one word")));
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::ToolUse { call_id: Some(id), name, .. } if id == "tool-1" && name == "Read"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::ToolResult { call_id: Some(id), content, is_error: false } if id == "tool-1" && content == "file body"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::Result { text: Some(text), session: Some(session), cost: Some(cost), tokens: Some(2), is_error: false }
                if text == "pong" && session == "session-1" && *cost == 0.001
        )));
    }

    #[test]
    fn builds_the_stream_command_with_model_resume_and_permission() {
        let request = TurnRequest {
            prompt: "hi".into(),
            user_text: None,
            model: Some("opus".into()),
            permission: Permission::AcceptEdits,
            effort: None,
            resume: Some("session-1".into()),
            cwd: "/work".into(),
            chat: "chat-1".into(),
            turn: "turn-1".into(),
            mcp_config: None,
            environment: Vec::new(),
            context: None,
        };
        let spawn = Claude.spawn(Path::new("/bin/claude"), &request);
        let args = spawn.args;
        assert!(args.windows(2).any(|pair| pair == ["-p", "--output-format"]));
        assert!(args.windows(2).any(|pair| pair == ["--model", "opus"]));
        assert!(args.windows(2).any(|pair| pair == ["--resume", "session-1"]));
        assert!(args.windows(2).any(|pair| pair == ["--permission-mode", "acceptEdits"]));
        assert!(args.windows(2).any(|pair| pair[0] == "--allowedTools" && pair[1].contains("mcp__tunafin__delegate_task")));
        assert!(!args.contains(&"--mcp-config".to_owned()));
        let with_mcp = TurnRequest { mcp_config: Some("/tmp/mcp.json".into()), ..request.clone() };
        let args = Claude.spawn(Path::new("/bin/claude"), &with_mcp).args;
        assert!(args.windows(2).any(|pair| pair == ["--mcp-config", "/tmp/mcp.json"]));
        assert_eq!(
            Claude.spawn(Path::new("/bin/claude"), &TurnRequest { permission: Permission::Ask, ..request.clone() }).args.last().unwrap(),
            "manual"
        );
        assert_eq!(
            Claude.spawn(Path::new("/bin/claude"), &TurnRequest { permission: Permission::Plan, ..request }).args.last().unwrap(),
            "plan"
        );
    }

    #[test]
    fn passes_supported_effort_and_ignores_unknown_levels() {
        let request = TurnRequest {
            prompt: "hi".into(),
            user_text: None,
            model: None,
            permission: Permission::Ask,
            effort: None,
            resume: None,
            cwd: "/work".into(),
            chat: "chat-1".into(),
            turn: "turn-1".into(),
            mcp_config: None,
            environment: Vec::new(),
            context: None,
        };
        let args = Claude.spawn(Path::new("/bin/claude"), &TurnRequest { effort: Some("high".into()), ..request.clone() }).args;
        assert!(args.windows(2).any(|pair| pair == ["--effort", "high"]));
        let args = Claude.spawn(Path::new("/bin/claude"), &TurnRequest { effort: Some("auto".into()), ..request }).args;
        assert!(!args.contains(&"--effort".to_owned()));
    }

    #[test]
    fn the_prompt_is_one_user_message_line() {
        let line = Claude.prompt_line("say pong");
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["type"], "user");
        assert_eq!(value["message"]["content"][0]["text"], "say pong");
        assert_eq!(Claude.prompt_line("x").lines().count(), 1);
    }

    #[test]
    fn reads_the_cached_model_catalog() {
        let dir = std::env::temp_dir().join(format!("tunafin-claude-catalog-{}", std::process::id()));
        let cache = dir.join("cache/model-catalog");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("published.json"), r#"{"catalog":{"config":{}}}"#).unwrap();
        std::fs::write(
            cache.join("account.json"),
            r#"{"catalog":{"config":{"models":[{"id":"claude-opus-5-5","name":"Opus 5.5"},{"id":"claude-haiku-5-5","name":"Haiku 5.5"}]}}}"#,
        )
        .unwrap();
        let models = read_catalog(&cache).unwrap();
        assert_eq!(
            models.iter().map(|model| model.id.as_str()).collect::<Vec<_>>(),
            ["claude-opus-5-5", "claude-haiku-5-5"]
        );
        assert_eq!(models[0].label, "Opus 5.5");
        assert_eq!(models[0].context, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
