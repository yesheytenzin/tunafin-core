use super::runs::*;
use super::*;
    use crate::chats::agents::{AgentEvent, Spawn};
    use crate::chats::store::Session;
    use std::sync::Mutex as StdMutex;

    #[test]
    fn permission_strings_map_and_rank_with_plan_lowest() {
        assert!(matches!(permission(Some("plan")), Permission::Plan));
        assert!(matches!(permission(Some("supervised")), Permission::Ask));
        assert!(matches!(permission(Some("full_access")), Permission::Bypass));
        assert!(matches!(permission(Some("ask")), Permission::Ask));
        assert!(matches!(permission(Some("bypass")), Permission::Bypass));
        assert!(rank(Some("plan")) < rank(Some("supervised")));
        assert!(rank(Some("supervised")) < rank(Some("accept_edits")));
        assert!(rank(Some("accept_edits")) < rank(Some("full_access")));
    }

    fn path(name: &str) -> PathBuf {
        let dir = crate::test_tmp().join(format!("tunafin-runtime-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("tunafin.db")
    }

    fn store_at(db: &Path) -> Store {
        Store::open(db).unwrap()
    }

    fn sessions(db: &Path, chat: &str) -> Vec<Session> {
        store_at(db).sessions(chat).unwrap()
    }

    fn wait_until(label: &str, condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !condition() {
            if Instant::now() >= deadline {
                panic!("timed out waiting for {label}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_runs(db: &Path, runtime: &Runtime, chat: &str, count: usize) {
        wait_until("runs", || sessions(db, chat).len() >= count && !runtime.is_running(chat));
    }

    fn wait_outcome(runtime: &Runtime, chat: &str, cursor: i64, outcome: &str) -> Vec<Event> {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let events = runtime.events(chat, cursor, 200).unwrap();
            if events
                .iter()
                .any(|event| event.kind == "outcome" && event.payload["outcome"] == outcome)
            {
                return events;
            }
            if Instant::now() >= deadline {
                panic!("no {outcome} outcome; events: {events:#?}");
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    #[cfg(unix)]
    struct Fake {
        script: String,
        resume_script: Option<String>,
        requests: Arc<StdMutex<Vec<TurnRequest>>>,
        steering: bool,
    }

    #[cfg(unix)]
    impl Fake {
        fn new(script: impl Into<String>) -> Self {
            Self {
                script: script.into(),
                resume_script: None,
                requests: Arc::new(StdMutex::new(Vec::new())),
                steering: false,
            }
        }

        fn steering(script: impl Into<String>, steering: bool) -> Self {
            let mut fake = Self::new(script);
            fake.steering = steering;
            fake
        }

        fn requests(&self) -> Arc<StdMutex<Vec<TurnRequest>>> {
            Arc::clone(&self.requests)
        }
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
            vec!["fake-model".into()]
        }
        fn supports_resume(&self, _from: Option<&str>, _to: Option<&str>) -> bool {
            self.resume_script.is_some()
        }
        fn supports_steering(&self) -> bool {
            self.steering
        }
        fn spawn(&self, program: &Path, request: &TurnRequest) -> Spawn {
            self.requests.lock().unwrap().push(request.clone());
            let script = if request.resume.is_some() {
                self.resume_script.as_deref().unwrap_or(&self.script)
            } else {
                &self.script
            };
            Spawn { program: program.to_path_buf(), args: vec!["-c".into(), script.to_owned()] }
        }
        fn prompt_line(&self, prompt: &str) -> String {
            if self.steering { format!("{prompt}\n") } else { String::new() }
        }
        fn parse(&self, line: &str) -> Vec<AgentEvent> {
            crate::chats::agents::Claude.parse(line)
        }
    }

    #[cfg(unix)]
    struct Slow {
        slow: String,
        fast: String,
        requests: Arc<StdMutex<Vec<TurnRequest>>>,
    }

    #[cfg(unix)]
    impl Agent for Slow {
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
            vec!["fake-model".into()]
        }
        fn spawn(&self, program: &Path, request: &TurnRequest) -> Spawn {
            self.requests.lock().unwrap().push(request.clone());
            let script = if request.prompt.contains("parent work") { &self.slow } else { &self.fast };
            Spawn { program: program.to_path_buf(), args: vec!["-c".into(), script.clone()] }
        }
        fn prompt_line(&self, _prompt: &str) -> String {
            String::new()
        }
        fn parse(&self, line: &str) -> Vec<AgentEvent> {
            crate::chats::agents::Claude.parse(line)
        }
    }

    #[cfg(unix)]
    fn fixture() -> String {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/chats/agents/claude-stream.jsonl")
            .display()
            .to_string()
    }

    #[cfg(unix)]
    fn open(db: &Path, fake: Arc<dyn Agent>) -> Arc<Runtime> {
        Runtime::with_agent(db, fake).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn a_prompt_streams_events_and_the_cursor_pages() {
        let db = path("stream");
        let runtime = open(&db, Arc::new(Fake::new(format!("cat '{}'", fixture()))));
        let chat = runtime.new_chat("space", "test", None, None, None, db.parent().unwrap().to_str().unwrap()).unwrap();
        let reply = runtime.prompt(&chat.id, "say pong", &[]).unwrap();
        assert!(!reply.queued);
        assert!(reply.run.is_some());
        wait_runs(&db, &runtime, &chat.id, 1);
        let events = wait_outcome(&runtime, &chat.id, 0, "done");
        assert!(events.iter().any(|event| event.kind == "text"));
        let state = runtime.state(&chat.id).unwrap();
        assert_eq!(state["outcome"], "done");
        assert_eq!(state["status"], "idle");
        assert_eq!(state["queued"], 0);
        assert!(state["active"].is_null());
        let first = events.iter().find(|event| event.kind == "text").unwrap().id;
        let later = runtime.events(&chat.id, first, 100).unwrap();
        assert!(later.iter().all(|event| event.id > first));
        let messages = store_at(&db).messages_for_chat(&chat.id).unwrap();
        assert!(messages.iter().any(|message| {
            message.role == "assistant"
                && message.parts.iter().any(|part| matches!(part, Part::Text { text } if text == "pong"))
        }));
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn fork_at_a_turn_stops_at_that_point() {
        let db = path("fork-at");
        let runtime = open(&db, Arc::new(Fake::new("true")));
        let chat = runtime.new_chat("space", "test", None, None, None, db.parent().unwrap().to_str().unwrap()).unwrap();
        let store = store_at(&db);
        let first = store.create_turn(&chat.id, "user", Some("fake"), None).unwrap();
        store.add_message(&first.id, "user", &[Part::Text { text: "alpha-one".into() }], "complete").unwrap();
        store.add_message(&first.id, "assistant", &[Part::Text { text: "alpha-two".into() }], "complete").unwrap();
        let second = store.create_turn(&chat.id, "user", Some("fake"), None).unwrap();
        store.add_message(&second.id, "user", &[Part::Text { text: "beta-three".into() }], "complete").unwrap();
        drop(store);

        let fork = runtime.transfer(&chat.id, None, "fork", Some(&first.id)).unwrap();
        let packed: String = store_at(&db)
            .messages_for_chat(&fork.id)
            .unwrap()
            .iter()
            .flat_map(|message| message.parts.clone())
            .filter_map(|part| if let Part::Text { text } = part { Some(text) } else { None })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(packed.contains("alpha-one"), "fork pack missing the first turn: {packed}");
        assert!(packed.contains("alpha-two"), "fork pack missing the first turn's reply: {packed}");
        assert!(!packed.contains("beta-three"), "fork pack leaked a later turn: {packed}");

        let whole = runtime.transfer(&chat.id, None, "fork", None).unwrap();
        let full: String = store_at(&db)
            .messages_for_chat(&whole.id)
            .unwrap()
            .iter()
            .flat_map(|message| message.parts.clone())
            .filter_map(|part| if let Part::Text { text } = part { Some(text) } else { None })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(full.contains("beta-three"), "whole fork should include every turn: {full}");

        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn thread_read_pages_messages_and_lists_activity() {
        let db = path("read");
        let runtime = open(&db, Arc::new(Fake::new("true")));
        let chat = runtime.new_chat("space", "test", None, None, None, db.parent().unwrap().to_str().unwrap()).unwrap();
        let store = store_at(&db);
        for i in 0..5 {
            let turn = store.create_turn(&chat.id, "user", Some("fake"), Some("fake-model")).unwrap();
            store.add_message(&turn.id, "user", &[Part::Text { text: format!("q{i}") }], "complete").unwrap();
            store.add_message(&turn.id, "assistant", &[Part::Text { text: format!("a{i}") }], "complete").unwrap();
        }
        drop(store);

        let page = runtime.thread_read(&chat.id, "messages", 4, 0).unwrap();
        let newest = page["messages"].as_array().unwrap();
        assert_eq!(newest.len(), 4);
        assert_eq!(newest.last().unwrap()["text"], "a4");
        assert_eq!(page["total"], 10);
        assert_eq!(page["next"], 4);

        let older = runtime.thread_read(&chat.id, "messages", 4, 4).unwrap();
        let older = older["messages"].as_array().unwrap();
        assert_eq!(older.len(), 4);
        assert_eq!(older.last().unwrap()["text"], "a2");

        let activity = runtime.thread_read(&chat.id, "activity", 2, 0).unwrap();
        let turns = activity["activity"].as_array().unwrap();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0]["messages"], 2);
        assert_eq!(turns[0]["preview"], "q4");
        assert_eq!(activity["next"], 2);

        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn switching_the_model_hangs_a_divider_and_transfers_the_transcript() {
        let db = path("handoff");
        let fake = Fake::new(format!("cat '{}'", fixture()));
        let requests = fake.requests();
        let runtime = open(&db, Arc::new(fake));
        let chat = runtime.new_chat("space", "test", None, Some("opus"), None, db.parent().unwrap().to_str().unwrap()).unwrap();
        let first = runtime.prompt(&chat.id, "first question", &[]).unwrap();
        let turn = first.run.unwrap();
        wait_runs(&db, &runtime, &chat.id, 1);
        let store = store_at(&db);
        assert_eq!(store.turn(&turn).unwrap().unwrap().state, "done");
        assert_eq!(store.sessions(&chat.id).unwrap()[0].context.as_ref().unwrap()["plan"], "fresh");
        drop(store);

        runtime.set_model(&chat.id, Some("sonnet")).unwrap();
        runtime.prompt(&chat.id, "second question", &[]).unwrap();
        wait_runs(&db, &runtime, &chat.id, 2);

        let messages = store_at(&db).messages_for_chat(&chat.id).unwrap();
        assert!(messages.iter().any(|message| {
            message.parts.iter().any(|part| matches!(
                part,
                Part::Divider { text } if text.contains("Model changed from opus to sonnet") && text.contains("context carried")
            ))
        }));

        assert_eq!(sessions(&db, &chat.id)[1].context.as_ref().unwrap()["plan"], "transfer");
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let request = &requests[1];
        assert_eq!(request.resume, None);
        assert_eq!(request.user_text.as_deref(), Some("second question"));
        assert!(request.prompt.contains("User:\nfirst question"), "{}", request.prompt);
        assert!(request.prompt.contains("Assistant:"), "{}", request.prompt);
        assert!(request.prompt.contains("pong"), "{}", request.prompt);
        assert!(request.prompt.contains("The person's new message:\nsecond question"), "{}", request.prompt);
        let users = store_at(&db)
            .messages_for_chat(&chat.id)
            .unwrap()
            .into_iter()
            .filter(|message| message.role == "user")
            .flat_map(|message| message.parts)
            .filter_map(|part| match part {
                Part::Text { text } => Some(text),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(users, ["first question", "second question"]);
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_same_agent_turn_resumes_the_session() {
        let db = path("resume");
        let mut fake = Fake::new(format!("cat '{}'", fixture()));
        fake.resume_script = Some(format!("cat '{}'", fixture()));
        let requests = fake.requests();
        let runtime = open(&db, Arc::new(fake));
        let chat = runtime.new_chat("space", "test", None, Some("opus"), None, db.parent().unwrap().to_str().unwrap()).unwrap();
        runtime.prompt(&chat.id, "first", &[]).unwrap();
        wait_runs(&db, &runtime, &chat.id, 1);
        runtime.prompt(&chat.id, "second", &[]).unwrap();
        wait_runs(&db, &runtime, &chat.id, 2);
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].resume.as_deref(), Some("session-1"));
        assert!(requests[1].prompt.ends_with("second"), "{}", requests[1].prompt);
        assert!(!requests[1].prompt.contains("The person's new message"), "{}", requests[1].prompt);
        let sessions = sessions(&db, &chat.id);
        assert_eq!(sessions[1].context.as_ref().unwrap()["plan"], "resume");
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_resume_retries_once_with_a_transfer() {
        let db = path("resume-retry");
        let mut fake = Fake::new(format!("cat '{}'", fixture()));
        fake.resume_script = Some("exit 1".into());
        let requests = fake.requests();
        let runtime = open(&db, Arc::new(fake));
        let chat = runtime.new_chat("space", "test", None, Some("opus"), None, db.parent().unwrap().to_str().unwrap()).unwrap();
        runtime.prompt(&chat.id, "first", &[]).unwrap();
        wait_runs(&db, &runtime, &chat.id, 1);
        runtime.prompt(&chat.id, "retry", &[]).unwrap();
        wait_runs(&db, &runtime, &chat.id, 3);
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[1].resume.as_deref(), Some("session-1"));
        assert_eq!(requests[2].resume, None);
        assert!(requests[2].prompt.contains("The person's new message:\nretry"), "{}", requests[2].prompt);
        let outcomes = runtime.events(&chat.id, 0, 400).unwrap();
        assert!(outcomes.iter().any(|event| event.kind == "outcome" && event.payload["outcome"] == "failed"));
        assert!(outcomes.iter().any(|event| event.kind == "outcome" && event.payload["outcome"] == "done"));
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_second_prompt_queues_and_the_queue_drains_in_order() {
        let db = path("queue");
        let fake = Fake::new(format!("sleep 0.5; cat '{}'", fixture()));
        let requests = fake.requests();
        let runtime = open(&db, Arc::new(fake));
        let chat = runtime.new_chat("space", "test", None, None, None, db.parent().unwrap().to_str().unwrap()).unwrap();
        let first = runtime.prompt(&chat.id, "one", &[]).unwrap();
        assert_eq!(first.mode, "start");
        let second = runtime.prompt(&chat.id, "two", &[]).unwrap();
        let third = runtime.prompt(&chat.id, "three", &[]).unwrap();
        assert!(second.queued);
        assert!(third.queued);
        assert_eq!(second.mode, "queue");
        assert_eq!(runtime.queue(&chat.id).unwrap().len(), 2);
        assert!(runtime.is_running(&chat.id));
        assert_eq!(runtime.state(&chat.id).unwrap()["queued"], 2);

        wait_until("three sessions", || sessions(&db, &chat.id).len() == 3);
        wait_until("queue drained", || !runtime.is_running(&chat.id) && runtime.queue(&chat.id).unwrap().is_empty());
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[1].user_text.as_deref(), Some("two"));
        assert_eq!(requests[2].user_text.as_deref(), Some("three"));
        assert!(requests[1].prompt.contains("two"), "{}", requests[1].prompt);
        assert!(requests[2].prompt.contains("three"), "{}", requests[2].prompt);
        assert_eq!(runtime.state(&chat.id).unwrap()["queued"], 0);
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_steer_reaches_the_running_adapter() {
        let db = path("steer");
        let fake = Fake::steering(format!("read _; cat '{}'; read _; cat '{}'", fixture(), fixture()), true);
        let requests = fake.requests();
        let runtime = open(&db, Arc::new(fake));
        let chat = runtime.new_chat("space", "test", None, None, None, db.parent().unwrap().to_str().unwrap()).unwrap();
        runtime.prompt(&chat.id, "first", &[]).unwrap();
        let reply = runtime.send(&chat.id, "more", &[], "auto").unwrap();
        assert_eq!(reply.mode, "steer");
        assert!(!reply.queued);
        wait_until("steered run", || !runtime.is_running(&chat.id));
        assert_eq!(requests.lock().unwrap().len(), 1);
        let users = store_at(&db)
            .messages_for_chat(&chat.id)
            .unwrap()
            .into_iter()
            .filter(|message| message.role == "user")
            .flat_map(|message| message.parts)
            .filter_map(|part| match part {
                Part::Text { text } => Some(text),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(users, ["first", "more"]);
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn cancel_flips_the_whole_tree() {
        let db = path("cancel");
        let fake = Fake::new("sleep 10");
        let requests = fake.requests();
        let runtime = open(&db, Arc::new(fake));
        let chat = runtime.new_chat("space", "test", None, None, None, db.parent().unwrap().to_str().unwrap()).unwrap();
        let reply = runtime.prompt(&chat.id, "parent", &[]).unwrap();
        let parent_turn = reply.run.unwrap();
        let child = runtime
            .delegate(&parent_turn, "child task", DelegateOptions::default())
            .unwrap();
        wait_until("children running", || runtime.is_running(&chat.id) && runtime.is_running(&child.id));
        let cancelled = runtime.cancel(&chat.id, true).unwrap();
        assert_eq!(cancelled.len(), 2);
        assert!(cancelled.contains(&chat.id));
        assert!(cancelled.contains(&child.id));
        wait_until("tree idle", || !runtime.is_running(&chat.id) && !runtime.is_running(&child.id));
        let sessions = sessions(&db, &child.id);
        assert_eq!(sessions.last().map(|session| session.state.as_str()), Some("interrupted"));
        let delegation = runtime.delegations(Some(&chat.id)).unwrap();
        assert_eq!(delegation[0].status, "interrupted");
        assert_eq!(requests.lock().unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn delegates_are_idempotent_per_client_request() {
        let db = path("delegate-idempotent");
        let fake = Fake::new(format!("cat '{}'", fixture()));
        let runtime = open(&db, Arc::new(fake));
        let chat = runtime.new_chat("space", "test", None, None, None, db.parent().unwrap().to_str().unwrap()).unwrap();
        let reply = runtime.prompt(&chat.id, "parent", &[]).unwrap();
        let parent_turn = reply.run.unwrap();
        wait_until("parent done", || !runtime.is_running(&chat.id));
        let options = DelegateOptions {
            client_request: Some("request-1".into()),
            ..DelegateOptions::default()
        };
        let first = runtime.delegate(&parent_turn, "child task", options.clone()).unwrap();
        let second = runtime.delegate(&parent_turn, "child task", options).unwrap();
        assert_eq!(first.id, second.id);
        assert_eq!(runtime.delegations(Some(&chat.id)).unwrap().len(), 1);
        assert_eq!(runtime.children(&chat.id).unwrap().len(), 1);
        wait_until("woken", || {
            runtime.delegations(Some(&chat.id)).unwrap().first().is_some_and(|delegation| delegation.delivered)
                && !runtime.is_running(&chat.id)
                && !runtime.is_running(&first.id)
        });
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_finished_child_wakes_the_parent_exactly_once() {
        let db = path("wake");
        let fake = Fake::new(format!("cat '{}'", fixture()));
        let requests = fake.requests();
        let runtime = open(&db, Arc::new(fake));
        let chat = runtime.new_chat("space", "test", None, None, None, db.parent().unwrap().to_str().unwrap()).unwrap();
        let reply = runtime.prompt(&chat.id, "parent work", &[]).unwrap();
        let parent_turn = reply.run.unwrap();
        wait_until("parent done", || !runtime.is_running(&chat.id));
        let _child = runtime
            .delegate(&parent_turn, "child task", DelegateOptions::default())
            .unwrap();
        wait_until("parent woken", || sessions(&db, &chat.id).len() >= 2 && !runtime.is_running(&chat.id));

        let delegation = runtime.delegations(Some(&chat.id)).unwrap();
        assert_eq!(delegation[0].status, "done");
        assert_eq!(delegation[0].result.as_deref(), Some("pong"));
        assert!(delegation[0].delivered);
        let dividers = store_at(&db)
            .messages_for_chat(&chat.id)
            .unwrap()
            .into_iter()
            .flat_map(|message| message.parts)
            .filter(|part| matches!(part, Part::Divider { text } if text.starts_with("Subagent ") && text.ends_with(" finished")))
            .count();
        assert_eq!(dividers, 1);
        assert_eq!(requests.lock().unwrap().len(), 3);

        runtime.prompt(&chat.id, "next question", &[]).unwrap();
        wait_runs(&db, &runtime, &chat.id, 3);
        assert_eq!(requests.lock().unwrap().len(), 4);
        let dividers = store_at(&db)
            .messages_for_chat(&chat.id)
            .unwrap()
            .into_iter()
            .flat_map(|message| message.parts)
            .filter(|part| matches!(part, Part::Divider { text } if text.starts_with("Subagent ") && text.ends_with(" finished")))
            .count();
        assert_eq!(dividers, 1);
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn task_status_reports_the_child_work_state() {
        let db = path("task-status");
        let gate = db.parent().unwrap().join("parent-gate");
        let requests = Arc::new(StdMutex::new(Vec::new()));
        let runtime = open(
            &db,
            Arc::new(Slow {
                slow: format!("while [ ! -f '{}' ]; do sleep 0.02; done; cat '{}'", gate.display(), fixture()),
                fast: format!("cat '{}'", fixture()),
                requests: Arc::clone(&requests),
            }),
        );
        let chat = runtime.new_chat("space", "test", None, None, None, db.parent().unwrap().to_str().unwrap()).unwrap();
        let reply = runtime.prompt(&chat.id, "parent work", &[]).unwrap();
        let parent_turn = reply.run.unwrap();
        let child = runtime
            .delegate(&parent_turn, "child task", DelegateOptions::default())
            .unwrap();
        wait_until("child done", || !runtime.is_running(&child.id));
        let status = runtime.task_status(&child.id).unwrap();
        assert_eq!(status["thread"], child.id);
        assert_eq!(status["status"], "done");
        assert_eq!(status["work_state"], "result_available");
        assert_eq!(status["result"], "pong");
        assert_eq!(status["depth"], 1);
        assert_eq!(status["agent"], "fake");
        let run = runtime.delegations(Some(&chat.id)).unwrap()[0].child_run.clone().unwrap();
        let finished = runtime.thread_wait(&child.id, Some(&run), 60000).unwrap();
        assert_eq!(finished["ended"], true);
        assert_eq!(finished["status"], "done");

        std::fs::write(&gate, "").unwrap();
        wait_until("parent idle", || !runtime.is_running(&chat.id));
        let status = runtime.task_status(&child.id).unwrap();
        assert_eq!(status["work_state"], "result_available");
        runtime.prompt(&chat.id, "follow up", &[]).unwrap();
        wait_runs(&db, &runtime, &chat.id, 2);
        let status = runtime.task_status(&child.id).unwrap();
        assert_eq!(status["work_state"], "done");
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn transfer_forks_a_pack_and_merges_back() {
        let db = path("transfer");
        let fake = Fake::new(format!("cat '{}'", fixture()));
        let requests = fake.requests();
        let runtime = open(&db, Arc::new(fake));
        let chat = runtime.new_chat("space", "test", None, None, None, db.parent().unwrap().to_str().unwrap()).unwrap();
        runtime.prompt(&chat.id, "fork me", &[]).unwrap();
        wait_until("source done", || !runtime.is_running(&chat.id));
        let fork = runtime.transfer(&chat.id, None, "fork", None).unwrap();
        let pack = store_at(&db)
            .messages_for_chat(&fork.id)
            .unwrap()
            .into_iter()
            .flat_map(|message| message.parts)
            .filter_map(|part| match part {
                Part::Text { text } => Some(text),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(pack.contains("User:\nfork me"), "{pack}");
        assert!(pack.contains("pong"), "{pack}");
        runtime.prompt(&fork.id, "continue", &[]).unwrap();
        wait_runs(&db, &runtime, &fork.id, 1);
        assert!(requests.lock().unwrap().last().unwrap().prompt.contains("User:\nfork me"));
        let merged = runtime.transfer(&chat.id, Some(&fork.id), "merge_back", None).unwrap();
        assert_eq!(merged.id, fork.id);
        let texts = store_at(&db)
            .messages_for_chat(&fork.id)
            .unwrap()
            .into_iter()
            .flat_map(|message| message.parts)
            .filter_map(|part| match part {
                Part::Text { text } => Some(text),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(texts.iter().any(|text| text == "pong"));
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn chat_settings_and_adapters_are_visible() {
        let db = path("settings");
        let runtime = open(&db, Arc::new(Fake::new("true")));
        let chat = runtime.new_chat("space", "test", None, Some("one"), Some("ask"), db.parent().unwrap().to_str().unwrap()).unwrap();
        assert_eq!(runtime.agents()[0]["key"], "fake");
        assert_eq!(runtime.models("fake", false).unwrap(), ["fake-model"]);
        assert_eq!(runtime.model_options("fake", true).unwrap()[0].id, "fake-model");
        assert_eq!(runtime.set_model(&chat.id, Some("two")).unwrap().model.as_deref(), Some("two"));
        assert_eq!(runtime.set_permission(&chat.id, Some("bypass")).unwrap().permission.as_deref(), Some("bypass"));
        assert!(runtime.set_agent(&chat.id, "other").is_err());
        let configured = runtime.configure(&chat.id, None, Some("three"), None, Some("high")).unwrap();
        assert_eq!(configured.effort.as_deref(), Some("high"));
        assert_eq!(configured.model.as_deref(), Some("three"));
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_child_inherits_the_parent_model_and_cannot_exceed_its_permission() {
        let db = path("inherit");
        let runtime = open(&db, Arc::new(Fake::new("true")));
        let chat = runtime
            .new_chat("space", "test", None, Some("fake-model"), Some("ask"), db.parent().unwrap().to_str().unwrap())
            .unwrap();
        let turn = store_at(&db).create_turn(&chat.id, "user", Some("fake"), Some("fake-model")).unwrap();
        let child = runtime
            .delegate(
                &turn.id,
                "child task",
                DelegateOptions { permission: Some("full_access".into()), ..DelegateOptions::default() },
            )
            .unwrap();
        assert_eq!(child.model.as_deref(), Some("fake-model"));
        assert_eq!(child.permission.as_deref(), Some("ask"));
        wait_until("child idle", || !runtime.is_running(&child.id));
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }
