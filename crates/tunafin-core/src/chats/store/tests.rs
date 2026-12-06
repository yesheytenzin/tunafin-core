    use super::*;
    use serde_json::json;

    fn store() -> Store {
        Store::open_in_memory().unwrap()
    }

    fn chat(store: &Store) -> Chat {
        store
            .create_chat(NewChat {
                space: "space-1",
                machine: None,
                title: "Fix the tests",
                agent: "claude",
                model: Some("opus"),
                permission: Some("ask"),
                effort: Some("medium"),
                cwd: "/work",
            })
            .unwrap()
    }

    fn subchat(store: &Store, parent_chat: &str, parent_turn: &str, depth: i64) -> Chat {
        store
            .create_subchat(
                NewChat {
                    space: "space-1",
                    machine: None,
                    title: "Child",
                    agent: "claude",
                    model: Some("opus"),
                    permission: Some("ask"),
                    effort: Some("medium"),
                    cwd: "/work",
                },
                parent_chat,
                parent_turn,
                depth,
            )
            .unwrap()
    }

    fn turn(store: &Store, chat: &str) -> Turn {
        store.create_turn(chat, "user", Some("claude"), Some("opus")).unwrap()
    }

    fn session(store: &Store, chat: &str, turn: &str) -> Session {
        store
            .start_session(NewSession {
                chat,
                turn: Some(turn),
                agent: "claude",
                model: Some("opus"),
                argv: &["claude".into(), "-p".into()],
                cwd: "/work",
                pid: Some(4242),
                context: None,
            })
            .unwrap()
    }

    #[test]
    fn migrates_from_empty_and_runs_twice_without_losing_data() {
        let mut store = store();
        let version: i64 = store.conn.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let chat = chat(&store);
        store.migrate().unwrap();
        let version: i64 = store.conn.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        assert_eq!(store.chat(&chat.id).unwrap().unwrap().title, "Fix the tests");
    }

    #[test]
    fn migration_keeps_v1_rows_and_fills_the_new_columns() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        conn.execute(
            "INSERT INTO chat (id, space, title, agent, cwd, created, updated, archived)
             VALUES ('chat-root', 's', 'Root', 'claude', '/w', 1, 2, 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO chat (id, space, title, agent, cwd, created, updated, archived)
             VALUES ('chat-child', 's', 'Child', 'claude', '/w', 3, 4, 0)",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO turn (id, chat, idx, role, created) VALUES ('turn-1', 'chat-root', 1, 'assistant', 5)", [])
            .unwrap();
        conn.execute(
            "INSERT INTO message (id, turn, role, parts, status, created) VALUES ('message-1', 'turn-1', 'assistant', '[]', 'streaming', 6)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session (id, chat, turn_start, agent, argv, cwd, state, started)
             VALUES ('session-1', 'chat-child', 'turn-1', 'claude', '[]', '/w', 'failed', 7)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO delegation (id, parent_chat, parent_turn, child_chat, created)
             VALUES ('delegation-1', 'chat-root', 'turn-1', 'chat-child', 8)",
            [],
        )
        .unwrap();

        let store = Store::prepare(conn).unwrap();
        let version: i64 = store.conn.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let root = store.chat("chat-root").unwrap().unwrap();
        assert_eq!(root.title, "Root");
        assert_eq!((root.depth, root.kind.as_str(), root.status.as_str()), (0, "root", "idle"));
        assert!(root.parent_chat.is_none() && root.parent_turn.is_none());
        assert!(!root.pinned && !root.unread && root.settled_at.is_none() && root.snoozed_until.is_none());
        assert_eq!(store.turn("turn-1").unwrap().unwrap().state, "done");
        assert_eq!(store.messages_for_turn("turn-1").unwrap()[0].status, "interrupted");
        assert!(!store.messages_for_turn("turn-1").unwrap()[0].consumed);
        assert_eq!(store.delegation("delegation-1").unwrap().unwrap().status, "failed");
    }

    #[test]
    fn fresh_database_starts_threads_at_root_and_turns_running() {
        let store = store();
        let root = chat(&store);
        assert_eq!((root.depth, root.kind.as_str(), root.status.as_str()), (0, "root", "idle"));
        let running = turn(&store, &root.id);
        assert_eq!(running.state, "running");
        assert!(running.context.is_none());
        let divider = store.create_system_turn(&root.id, "claude", Some("sonnet")).unwrap();
        assert_eq!((divider.role.as_str(), divider.state.as_str()), ("system", "done"));
        let mut context = json!({ "mode": "transfer", "chars": 12 });
        store.set_turn_state(&running.id, "running", Some(&context)).unwrap();
        assert_eq!(store.turn(&running.id).unwrap().unwrap().context.as_ref(), Some(&context));
        store.set_turn_state(&running.id, "done", None).unwrap();
        let finished = store.turn(&running.id).unwrap().unwrap();
        assert_eq!((finished.state.as_str(), finished.context.as_ref()), ("done", Some(&context)));
        context = json!({ "mode": "resume" });
        store.set_turn_state(&running.id, "done", Some(&context)).unwrap();
        assert_eq!(store.turn(&running.id).unwrap().unwrap().context, Some(context));
    }

    #[test]
    fn restart_marks_running_sessions_interrupted_and_returns_their_pids() {
        let store = store();
        let chat = chat(&store);
        let turn = turn(&store, &chat.id);
        let running = session(&store, &chat.id, &turn.id);
        store.add_message(&turn.id, "assistant", &[Part::Text { text: "half".into() }], "streaming").unwrap();

        let interrupted = store.recover().unwrap();
        assert_eq!(interrupted.len(), 1);
        assert_eq!(interrupted[0].id, running.id);
        assert_eq!(interrupted[0].pid, Some(4242));
        let after = store.session(&running.id).unwrap().unwrap();
        assert_eq!(after.state, "interrupted");
        assert!(after.ended.is_some());
        let messages = store.messages_for_chat(&chat.id).unwrap();
        assert_eq!(messages[0].status, "interrupted");
        assert!(store.recover().unwrap().is_empty());
    }

    #[test]
    fn recover_marks_running_turns_chats_and_delegations_interrupted() {
        let store = store();
        let parent = chat(&store);
        let turn = turn(&store, &parent.id);
        store.set_chat_status(&parent.id, "working").unwrap();
        let running = session(&store, &parent.id, &turn.id);
        let child = subchat(&store, &parent.id, &turn.id, 1);
        let delegation = store
            .create_delegation(NewDelegation {
                parent_chat: &parent.id,
                parent_turn: &turn.id,
                child_chat: &child.id,
                purpose: None,
                agent: Some("claude"),
                model: None,
                isolation: None,
                client_request: None,
                context: None,
                status: "queued",
            })
            .unwrap();
        store.start_delegation(&delegation.id).unwrap();

        store.recover().unwrap();
        assert_eq!(store.session(&running.id).unwrap().unwrap().state, "interrupted");
        assert_eq!(store.turn(&turn.id).unwrap().unwrap().state, "interrupted");
        assert_eq!(store.chat(&parent.id).unwrap().unwrap().status, "interrupted");
        assert_eq!(store.delegation(&delegation.id).unwrap().unwrap().status, "interrupted");
    }

    #[test]
    fn subchats_nest_and_tree_queries_follow_parents() {
        let store = store();
        let root = chat(&store);
        let turn = turn(&store, &root.id);
        let child = subchat(&store, &root.id, &turn.id, 1);
        let grandchild = subchat(&store, &child.id, &turn.id, 2);
        assert_eq!((child.depth, child.kind.as_str(), child.status.as_str()), (1, "subagent", "queued"));
        assert_eq!(child.parent_chat.as_deref(), Some(root.id.as_str()));
        assert_eq!(child.parent_turn.as_deref(), Some(turn.id.as_str()));

        let children: Vec<String> = store.children(&root.id).unwrap().into_iter().map(|chat| chat.id).collect();
        assert_eq!(children, vec![child.id.clone()]);
        let descendants: Vec<String> = store.descendants(&root.id).unwrap().into_iter().map(|chat| chat.id).collect();
        assert_eq!(descendants, vec![child.id.clone(), grandchild.id.clone()]);
        assert_eq!(store.threads(false).unwrap().len(), 3);

        store.archive_chat(&child.id, true).unwrap();
        assert_eq!(store.threads(false).unwrap().len(), 2);
        assert_eq!(store.threads(true).unwrap().len(), 3);
    }

    #[test]
    fn organize_snooze_sets_and_clears_the_wake_time() {
        let store = store();
        let chat = chat(&store);
        store.organize_chat(&chat.id, None, None, None, None, Some(5_000)).unwrap();
        assert_eq!(store.chat(&chat.id).unwrap().unwrap().snoozed_until, Some(5_000));
        store.organize_chat(&chat.id, Some(true), None, None, None, None).unwrap();
        let after = store.chat(&chat.id).unwrap().unwrap();
        assert!(after.pinned);
        assert_eq!(after.snoozed_until, Some(5_000));
        store.organize_chat(&chat.id, None, None, None, None, Some(0)).unwrap();
        assert!(store.chat(&chat.id).unwrap().unwrap().snoozed_until.is_none());
    }

    #[test]
    fn worktree_setter_repoints_cwd_and_records_the_branch() {
        let store = store();
        let chat = chat(&store);
        assert!(chat.branch.is_none());
        store.set_chat_worktree(&chat.id, "/work/.worktrees/fix", "tunafin/fix").unwrap();
        let moved = store.chat(&chat.id).unwrap().unwrap();
        assert_eq!(moved.cwd, "/work/.worktrees/fix");
        assert_eq!(moved.branch.as_deref(), Some("tunafin/fix"));
    }

    #[test]
    fn search_matches_titles_and_skips_subagents_by_default() {
        let store = store();
        let root = chat(&store);
        let root_turn = turn(&store, &root.id);
        store.add_message(&root_turn.id, "assistant", &[Part::Text { text: "banana split".into() }], "complete").unwrap();
        let child = subchat(&store, &root.id, &root_turn.id, 1);
        let child_turn = turn(&store, &child.id);
        store.add_message(&child_turn.id, "assistant", &[Part::Text { text: "banana bread".into() }], "complete").unwrap();

        let hidden: Vec<String> = store.search_messages("banana", 10, false).unwrap().into_iter().map(|m| m.chat).collect();
        assert_eq!(hidden, vec![root.id.clone()]);
        assert_eq!(store.search_messages("banana", 10, true).unwrap().len(), 2);

        let titled: Vec<String> = store.search_chats("Fix", 10, false).unwrap().into_iter().map(|c| c.id).collect();
        assert_eq!(titled, vec![root.id.clone()]);
        assert!(store.search_chats("Child", 10, false).unwrap().is_empty());
        assert_eq!(store.search_chats("Child", 10, true).unwrap().len(), 1);
    }

    #[test]
    fn queued_prompts_keep_order_and_are_taken_once() {
        let store = store();
        let chat = chat(&store);
        let first = store.queue_prompt(&chat.id, "first", &json!(["a.png"]), "queue").unwrap();
        let second = store.queue_prompt(&chat.id, "second", &json!([]), "steer").unwrap();
        assert_eq!(first.attachments, "[\"a.png\"]");
        assert_eq!(first.mode, "queue");
        let queued: Vec<String> = store.queued(&chat.id).unwrap().into_iter().map(|prompt| prompt.text).collect();
        assert_eq!(queued, vec!["first", "second"]);

        let taken = store.take_queued(&chat.id).unwrap().unwrap();
        assert_eq!(taken.id, first.id);
        assert_eq!(store.queued(&chat.id).unwrap().len(), 1);
        assert!(store.remove_queued(&second.id).unwrap());
        assert!(!store.remove_queued(&second.id).unwrap());
        assert!(store.take_queued(&chat.id).unwrap().is_none());
    }

    #[test]
    fn delegation_lifecycle_runs_start_to_delivery() {
        let store = store();
        let parent = chat(&store);
        let turn = turn(&store, &parent.id);
        let child = subchat(&store, &parent.id, &turn.id, 1);
        let delegation = store
            .create_delegation(NewDelegation {
                parent_chat: &parent.id,
                parent_turn: &turn.id,
                child_chat: &child.id,
                purpose: Some("do it"),
                agent: Some("claude"),
                model: Some("opus"),
                isolation: Some("shared"),
                client_request: Some("req-1"),
                context: None,
                status: "queued",
            })
            .unwrap();
        assert_eq!((delegation.status.as_str(), delegation.delivered), ("queued", false));
        assert_eq!(store.delegation(&delegation.id).unwrap().unwrap().id, delegation.id);
        assert_eq!(
            store.delegation_by_request(&turn.id, "req-1").unwrap().unwrap().id,
            delegation.id
        );
        assert!(store.delegation_by_request(&turn.id, "req-2").unwrap().is_none());
        assert_eq!(store.delegation_for_child(&child.id).unwrap().unwrap().id, delegation.id);
        assert_eq!(store.delegations(&parent.id).unwrap().len(), 1);
        assert_eq!(store.all_delegations().unwrap().len(), 1);
        assert!(store.pending_results(&parent.id).unwrap().is_empty());

        store.start_delegation(&delegation.id).unwrap();
        store.set_delegation_run(&delegation.id, "turn-child").unwrap();
        store.set_delegation_worktree(&delegation.id, "/work/tree").unwrap();
        let running = store.delegation(&delegation.id).unwrap().unwrap();
        assert_eq!((running.status.as_str(), running.child_run.as_deref(), running.worktree.as_deref()), ("running", Some("turn-child"), Some("/work/tree")));
        assert!(running.started.is_some());
        assert!(store.pending_results(&parent.id).unwrap().is_empty());

        store.finish_delegation(&delegation.id, "done", Some("all good"), Some("message-1")).unwrap();
        let finished = store.delegation(&delegation.id).unwrap().unwrap();
        assert_eq!(finished.status, "done");
        assert_eq!(finished.result.as_deref(), Some("all good"));
        assert_eq!(finished.result_message.as_deref(), Some("message-1"));
        assert!(finished.ended.is_some() && !finished.delivered);
        assert_eq!(store.pending_results(&parent.id).unwrap().len(), 1);

        store.deliver_delegation(&delegation.id).unwrap();
        assert!(store.pending_results(&parent.id).unwrap().is_empty());
        assert!(store.delegation(&delegation.id).unwrap().unwrap().delivered);
    }

    #[test]
    fn messages_keep_consumed_and_can_be_deleted() {
        let store = store();
        let chat = chat(&store);
        let turn = turn(&store, &chat.id);
        let message = store.add_message(&turn.id, "assistant", &[], "complete").unwrap();
        store.set_message_consumed(&message.id, true).unwrap();
        store.update_message(&message.id, &[Part::Text { text: "done".into() }], Some(3), Some(0.5), "complete").unwrap();
        let stored = store.messages_for_turn(&turn.id).unwrap();
        assert!(stored[0].consumed);
        assert_eq!(stored[0].parts, vec![Part::Text { text: "done".into() }]);
        store.delete_message(&message.id).unwrap();
        assert!(store.messages_for_turn(&turn.id).unwrap().is_empty());
    }

    #[test]
    fn trimming_events_keeps_the_messages_and_the_cursor_moving() {
        let store = store();
        let chat = chat(&store);
        let turn = turn(&store, &chat.id);
        let session = session(&store, &chat.id, &turn.id);
        store.add_message(&turn.id, "assistant", &[Part::Text { text: "kept".into() }], "complete").unwrap();
        for index in 0..5 {
            store.append_event(&session.id, "tick", &json!({ "index": index })).unwrap();
        }

        assert_eq!(store.trim_events(&session.id, 2).unwrap(), 3);
        let events = store.events(&session.id, 0, 100).unwrap();
        assert_eq!(events.iter().map(|event| event.cursor).collect::<Vec<_>>(), vec![4, 5]);
        assert_eq!(store.append_event(&session.id, "tick", &json!({})).unwrap(), 6);
        assert_eq!(store.messages_for_chat(&chat.id).unwrap().len(), 1);
    }

    #[test]
    fn events_page_after_a_cursor() {
        let store = store();
        let chat = chat(&store);
        let turn = turn(&store, &chat.id);
        let session = session(&store, &chat.id, &turn.id);
        for index in 0..3 {
            store.append_event(&session.id, "tick", &json!({ "index": index })).unwrap();
        }

        let first = store.events(&session.id, 0, 2).unwrap();
        assert_eq!(first.len(), 2);
        assert_eq!(first[1].cursor, 2);
        let rest = store.events(&session.id, first[1].cursor, 10).unwrap();
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].payload, json!({ "index": 2 }));
    }

    #[test]
    fn message_parts_round_trip() {
        let store = store();
        let chat = chat(&store);
        let turn = turn(&store, &chat.id);
        let parts = vec![
            Part::Text { text: "hello".into() },
            Part::Tool {
                name: "read".into(),
                call_id: Some("call-1".into()),
                input: json!({ "path": "/work/a" }),
                output: Some(json!({ "text": "ok" })),
                status: "done".into(),
            },
            Part::Error { message: "boom".into() },
            Part::Divider { text: "Model changed to sonnet".into() },
        ];
        store.add_message(&turn.id, "assistant", &parts, "complete").unwrap();
        let messages = store.messages_for_chat(&chat.id).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].parts, parts);
    }

    #[test]
    fn sessions_turns_and_agent_settings_stay_with_their_chat() {
        let store = store();
        let chat = chat(&store);
        let first = turn(&store, &chat.id);
        let second = store.create_turn(&chat.id, "assistant", Some("claude"), Some("opus")).unwrap();
        assert_eq!((first.idx, second.idx), (1, 2));
        let context = json!({ "mode": "fresh" });
        let started = store
            .start_session(NewSession {
                chat: &chat.id,
                turn: Some(&first.id),
                agent: "claude",
                model: Some("opus"),
                argv: &["claude".into(), "-p".into()],
                cwd: "/work",
                pid: None,
                context: Some(&context),
            })
            .unwrap();
        assert_eq!(started.context.as_ref(), Some(&context));
        store.end_session(&started.id, "failed", Some("boom")).unwrap();
        let sessions = store.sessions(&chat.id).unwrap();
        assert_eq!((sessions[0].state.as_str(), sessions[0].error.as_deref()), ("failed", Some("boom")));
        assert!(sessions[0].ended.is_some());

        store.set_agent_setting("claude", Some("sonnet"), Some("allow"), &json!({ "fast": true })).unwrap();
        store.set_agent_setting("claude", Some("opus"), None, &json!({})).unwrap();
        let setting = store.agent_setting("claude").unwrap().unwrap();
        assert_eq!(setting.model.as_deref(), Some("opus"));
        assert!(setting.permission.is_none());
    }

    #[test]
    fn handoffs_keep_the_latest_per_chat() {
        let store = store();
        let chat = chat(&store);
        let first = store
            .save_handoff(NewHandoff {
                chat: &chat.id,
                from_agent: Some("claude"),
                from_model: Some("opus"),
                to_agent: None,
                to_model: None,
                text: "hello 日本",
            })
            .unwrap();
        assert_eq!(first.chars, "hello 日本".chars().count() as i64);
        let second = store
            .save_handoff(NewHandoff {
                chat: &chat.id,
                from_agent: None,
                from_model: None,
                to_agent: Some("codex"),
                to_model: Some("o3"),
                text: "newer",
            })
            .unwrap();
        let latest = store.latest_handoff(&chat.id).unwrap().unwrap();
        assert_eq!(latest.id, second.id);
        assert_eq!(latest.to_agent.as_deref(), Some("codex"));
        assert_ne!(first.id, second.id);
    }

    #[test]
    fn import_copies_a_database_once_and_rewrites_attachments() {
        let dir = crate::test_tmp().join(format!("tunafin-import-{}-{}", std::process::id(), now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let source_path = dir.join("old.db");
        let source = Store::open(&source_path).unwrap();
        let chat = chat(&source);
        let turn = turn(&source, &chat.id);
        subchat(&source, &chat.id, &turn.id, 1);
        let file = dir.join("note.txt");
        std::fs::write(&file, b"hello").unwrap();
        source.add_attachment(&chat.id, None, file.to_str().unwrap(), Some("text/plain"), 5).unwrap();
        drop(source);

        let target = store();
        let chats = dir.join("chats");
        assert_eq!(target.import_from(&source_path, &chats).unwrap(), (true, 2));
        assert_eq!(target.chats(false).unwrap().len(), 2);
        let attachments = target.attachments(&chat.id).unwrap();
        assert_eq!(attachments.len(), 1);
        let copied = std::path::Path::new(&attachments[0].path);
        assert_eq!(std::fs::read(copied).unwrap(), b"hello");
        assert!(copied.starts_with(chats.join(&chat.id)));
        assert_eq!(target.import_from(&source_path, &chats).unwrap(), (false, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }
