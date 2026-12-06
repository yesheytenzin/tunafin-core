use super::{
    Agent, AgentEvent, EffortOption, ModelOption, Permission, Spawn, TurnRequest, supported_effort,
};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub struct Omp;

static MODELS: super::ModelCache = super::ModelCache::new();

impl Agent for Omp {
    fn key(&self) -> &'static str {
        "omp"
    }

    fn name(&self) -> &'static str {
        "Oh My Pi"
    }

    fn installed(&self) -> Option<PathBuf> {
        super::find_on_path("omp")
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
            ("auto", "Auto"),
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
        let result = super::probe_output(&program, &["models", "--json"]).and_then(|text| parse_models(&text));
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
        let mut args = vec!["--print".to_owned(), "--mode=json".to_owned()];
        if let Some(model) = &request.model {
            args.extend(["--model".into(), model.clone()]);
        }
        if let Some(resume) = &request.resume {
            args.push(format!("--resume={resume}"));
        }
        if request.permission == Permission::Plan {
            args.push("--tools=read,grep,find,ls".into());
        }
        if let Some(effort) = supported_effort(&self.effort_levels(), &request.effort) {
            args.push(format!("--thinking={effort}"));
        }
        args.push("--".into());
        args.push(request.prompt.clone());
        Spawn { program: program.to_path_buf(), args }
    }

    fn prompt_line(&self, _prompt: &str) -> String {
        String::new()
    }

    fn parse(&self, line: &str) -> Vec<AgentEvent> {
        super::pi::parse_event(line)
    }
}

fn parse_models(text: &str) -> Result<Vec<ModelOption>, String> {
    let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let options: Vec<ModelOption> = value["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|model| model["kind"].as_str().map_or(true, |kind| kind == "chat"))
        .filter_map(|model| {
            let id = model["selector"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| Some(format!("{}/{}", model["provider"].as_str()?, model["id"].as_str()?)))?;
            Some(ModelOption {
                id: id.clone(),
                label: model["name"].as_str().unwrap_or(&id).to_owned(),
                context: model["contextWindow"].as_u64().map(|context| context as usize),
            })
        })
        .collect();
    if options.is_empty() { Err("the omp model catalog is empty".into()) } else { Ok(options) }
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
    fn builds_the_print_command_with_model_resume_and_read_only_tools() {
        let args = Omp.spawn(Path::new("/bin/omp"), &request()).args;
        assert_eq!(args[0], "--print");
        assert_eq!(args[1], "--mode=json");
        assert!(args.windows(2).any(|pair| pair == ["--model", "opencode-go/claude-haiku-5-5"]));
        assert!(args.contains(&"--resume=session-1".to_owned()));
        assert!(args.contains(&"--tools=read,grep,find,ls".to_owned()));
        assert_eq!(args[args.len() - 1], "say pong");
        assert!(Omp.closes_stdin_after_prompt());
    }

    #[test]
    fn parses_the_model_catalog() {
        let models = parse_models(
            r#"{"models":[
                {"provider":"opencode-go","kind":"chat","id":"claude-haiku-5-5","selector":"opencode-go/claude-haiku-5-5","name":"Claude Haiku 5.5","contextWindow":1000000},
                {"provider":"opencode-go","kind":"embedding","id":"embed","selector":"opencode-go/embed","name":"Embed"}
            ]}"#,
        )
        .unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "opencode-go/claude-haiku-5-5");
        assert_eq!(models[0].label, "Claude Haiku 5.5");
        assert_eq!(models[0].context, Some(1_000_000));
    }

    #[test]
    fn parses_the_shared_event_stream() {
        let events = Omp.parse(r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"pong"}}"#);
        assert_eq!(events, [AgentEvent::Text { text: "pong".into() }]);
    }

    #[test]
    fn passes_supported_effort_and_ignores_unknown_levels() {
        let args = Omp.spawn(Path::new("/bin/omp"), &TurnRequest { effort: Some("auto".into()), ..request() }).args;
        assert!(args.contains(&"--thinking=auto".to_owned()));
        let args = Omp.spawn(Path::new("/bin/omp"), &TurnRequest { effort: Some("turbo".into()), ..request() }).args;
        assert!(!args.iter().any(|arg| arg.starts_with("--thinking")));
    }
}
