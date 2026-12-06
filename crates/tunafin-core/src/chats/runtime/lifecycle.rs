use super::runs::*;
use super::*;

impl Runtime {
    pub fn prompt(
        self: &Arc<Self>,
        chat: &str,
        text: &str,
        attachments: &[AttachmentRequest],
    ) -> Result<PromptReply> {
        self.send(chat, text, attachments, "auto")
    }

    pub fn send(
        self: &Arc<Self>,
        chat: &str,
        text: &str,
        attachments: &[AttachmentRequest],
        mode: &str,
    ) -> Result<PromptReply> {
        let (chat, adapter) = {
            let store = self.store();
            let chat = store.chat(chat)?.ok_or_else(|| anyhow!("no chat {chat:?}"))?;
            let adapter = self
                .adapters
                .get(&chat.agent)
                .cloned()
                .ok_or_else(|| anyhow!("no adapter for {:?}", chat.agent))?;
            (chat, adapter)
        };
        let display = display_text(text, attachments);
        let steerable = adapter.supports_steering();
        let mut slots = self.slots();
        let active = slots
            .get(&chat.id)
            .and_then(|slot| slot.run.as_ref())
            .map(|run| (run.turn.clone(), run.steer.clone()));
        if let Some((turn, steer_tx)) = active {
            let steer = steerable && mode != "queue";
            if steer && steer_tx.send(display.clone()).is_ok() {
                return Ok(PromptReply {
                    chat: chat.id,
                    queued: false,
                    mode: "steer".into(),
                    run: Some(turn),
                });
            }
            self.queue_locked(&mut slots, &chat.id, &display, attachments)?;
            return Ok(PromptReply { chat: chat.id, queued: true, mode: "queue".into(), run: None });
        }
        let input = RunInput {
            text: display.clone(),
            user_text: Some(display),
            attachments: attachments.to_vec(),
            force_transfer: false,
        };
        let turn = self.start_locked(&mut slots, &chat, input, None)?;
        Ok(PromptReply { chat: chat.id, queued: false, mode: "start".into(), run: Some(turn) })
    }

    pub fn interrupt(&self, chat: &str) -> bool {
        match self.slots().get(chat).and_then(|slot| slot.run.as_ref()) {
            Some(run) => {
                run.cancel.store(true, Ordering::SeqCst);
                true
            }
            None => false,
        }
    }

    pub fn cancel(self: &Arc<Self>, chat: &str, descendants: bool) -> Result<Vec<String>> {
        let mut ids = vec![chat.to_owned()];
        if descendants {
            ids.extend(self.store().descendants(chat)?.into_iter().map(|chat| chat.id));
        }
        let mut running = Vec::new();
        let mut removed = Vec::new();
        {
            let mut slots = self.slots();
            for id in &ids {
                let Some(slot) = slots.get_mut(id) else { continue };
                if let Some(run) = &slot.run {
                    run.cancel.store(true, Ordering::SeqCst);
                    running.push(id.clone());
                }
                removed.extend(slot.queued.drain(..).map(|prompt| prompt.id));
            }
        }
        {
            let store = self.store();
            for id in &ids {
                for prompt in store.queued(id)? {
                    removed.push(prompt.id);
                }
                for delegation in store.delegations(id)? {
                    if delegation.status == "queued" {
                        store.finish_delegation(&delegation.id, "cancelled", None, None)?;
                    }
                }
                if let Some(delegation) = store.delegation_for_child(id)?
                    && delegation.status == "queued"
                {
                    store.finish_delegation(&delegation.id, "cancelled", None, None)?;
                }
                if !running.contains(id) {
                    store.set_chat_status(id, "idle")?;
                }
            }
            for prompt in removed {
                store.remove_queued(&prompt)?;
            }
        }
        Ok(ids)
    }

    pub fn is_running(&self, chat: &str) -> bool {
        self.slots().get(chat).is_some_and(|slot| slot.run.is_some())
    }

    pub fn delegate(
        self: &Arc<Self>,
        parent_turn: &str,
        task: &str,
        options: DelegateOptions,
    ) -> Result<Chat> {
        let parent = {
            let store = self.store();
            let turn = store.turn(parent_turn)?.ok_or_else(|| anyhow!("no turn {parent_turn:?}"))?;
            store.chat(&turn.chat)?.ok_or_else(|| anyhow!("no chat {:?}", turn.chat))?
        };
        let existing = match options.client_request.as_deref() {
            Some(request) => {
                let store = self.store();
                store.delegation_by_request(parent_turn, request)?
            }
            None => None,
        };
        if let Some(existing) = existing {
            return self
                .chat(&existing.child_chat)?
                .ok_or_else(|| anyhow!("no chat {:?}", existing.child_chat));
        }
        if parent.depth >= MAX_DEPTH {
            bail!("delegation depth limit reached at {}", parent.depth);
        }
        let agent = options.agent.unwrap_or_else(|| parent.agent.clone());
        self.adapter(&agent)?;
        let (cwd, checkout, branch) = if options.isolation.as_deref() == Some("worktree") {
            let created = worktree::create(&self.settings.worktrees, Path::new(&parent.cwd), &slug(task))?;
            let path = created.path.to_string_lossy().into_owned();
            (path.clone(), Some(path), Some(created.branch))
        } else {
            (parent.cwd.clone(), None, None)
        };
        let title = options.title.as_deref().map(str::trim).filter(|title| !title.is_empty()).map_or_else(
            || {
                task.lines()
                    .find(|line| !line.trim().is_empty())
                    .map(|line| line.trim().chars().take(60).collect::<String>())
                    .filter(|line| !line.is_empty())
                    .unwrap_or_else(|| "Delegated task".into())
            },
            str::to_owned,
        );
        let model = match options.model.as_deref() {
            Some(model) => Some(model.to_owned()),
            None if agent == parent.agent && parent.model.is_some() => parent.model.clone(),
            None => self.settings.default_models.get(&agent).cloned(),
        };
        let effort = if agent == parent.agent {
            parent.effort.clone()
        } else {
            Some(self.settings.default_effort.clone())
        };
        let permission = match options.permission.as_deref() {
            Some(requested) if rank(Some(requested)) > rank(parent.permission.as_deref()) => {
                parent.permission.as_deref()
            }
            Some(requested) => Some(requested),
            None => parent.permission.as_deref(),
        };
        let child = {
            let store = self.store();
            let mut child = store.create_subchat(
                NewChat {
                    space: &parent.space,
                    machine: parent.machine.as_deref(),
                    title: &title,
                    agent: &agent,
                    model: model.as_deref(),
                    permission,
                    effort: effort.as_deref(),
                    cwd: &cwd,
                },
                &parent.id,
                parent_turn,
                parent.depth + 1,
            )?;
            if let Some(branch) = &branch {
                store.set_chat_branch(&child.id, branch)?;
                child.branch = Some(branch.clone());
            }
            let delegation = match store.create_delegation(NewDelegation {
                parent_chat: &parent.id,
                parent_turn,
                child_chat: &child.id,
                purpose: Some(task),
                agent: Some(&agent),
                model: model.as_deref(),
                isolation: options.isolation.as_deref(),
                client_request: options.client_request.as_deref(),
                context: options.context.as_deref(),
                status: "queued",
            }) {
                Ok(delegation) => delegation,
                Err(error) => {
                    if let Some(request) = options.client_request.as_deref()
                        && let Some(existing) = store.delegation_by_request(parent_turn, request)?
                    {
                        return store
                            .chat(&existing.child_chat)?
                            .ok_or_else(|| anyhow!("no chat {:?}", existing.child_chat));
                    }
                    return Err(error);
                }
            };
            if let Some(checkout) = &checkout {
                store.set_delegation_worktree(&delegation.id, checkout)?;
            }
            (child, delegation)
        };
        let can_start = {
            let store = self.store();
            let active_children = store
                .delegations(&parent.id)?
                .into_iter()
                .filter(|delegation| {
                    delegation.id != child.1.id
                        && matches!(delegation.status.as_str(), "queued" | "running")
                })
                .count();
            let active_total = store
                .all_delegations()?
                .into_iter()
                .filter(|delegation| {
                    delegation.id != child.1.id
                        && matches!(delegation.status.as_str(), "queued" | "running")
                })
                .count();
            active_children < self.settings.max_children && active_total < self.settings.max_total_children
        };
        if can_start {
            if let Err(error) = self.launch_delegation(&child.1, &parent) {
                let message = format!("{error:#}");
                let store = self.store();
                let _ = store.finish_delegation(&child.1.id, "failed", Some(&message), None);
                let _ = store.set_chat_status(&child.0.id, "idle");
                return Err(error);
            }
        }
        Ok(child.0)
    }

    pub fn delegate_many(
        self: &Arc<Self>,
        parent_turn: &str,
        tasks: Vec<DelegateTask>,
    ) -> Result<Vec<Chat>> {
        let mut chats = Vec::new();
        for task in tasks {
            chats.push(self.delegate(
                parent_turn,
                &task.task,
                DelegateOptions {
                    agent: task.agent,
                    model: task.model,
                    permission: None,
                    isolation: task.isolation,
                    context: task.context,
                    client_request: None,
                    title: None,
                },
            )?);
        }
        Ok(chats)
    }

    pub fn delegations(&self, parent: Option<&str>) -> Result<Vec<Delegation>> {
        let store = self.store();
        match parent {
            Some(parent) => store.delegations(parent),
            None => store.all_delegations(),
        }
    }

    pub fn queue(&self, chat: &str) -> Result<Vec<QueuedPrompt>> {
        self.store().queued(chat)
    }

    pub fn unqueue(&self, chat: &str, id: &str) -> Result<bool> {
        let belongs = self.store().queued(chat)?.iter().any(|prompt| prompt.id == id);
        if !belongs {
            return Ok(false);
        }
        let removed = self.store().remove_queued(id)?;
        if let Some(slot) = self.slots().get_mut(chat) {
            slot.queued.retain(|prompt| prompt.id != id);
        }
        Ok(removed)
    }

    pub fn wait(&self, chat: &str, timeout_ms: u64) -> Result<Value> {
        let deadline = Instant::now() + Duration::from_millis(if timeout_ms == 0 { DEFAULT_WAIT_MS } else { timeout_ms });
        loop {
            if !self.is_running(chat) {
                return self.wait_value(chat, true);
            }
            if Instant::now() >= deadline {
                return self.wait_value(chat, false);
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    pub fn thread_wait(&self, chat: &str, run: Option<&str>, timeout_ms: u64) -> Result<Value> {
        let Some(run) = run else {
            return self.wait(chat, timeout_ms);
        };
        let deadline = Instant::now() + Duration::from_millis(if timeout_ms == 0 { DEFAULT_WAIT_MS } else { timeout_ms });
        loop {
            let finished = {
                let store = self.store();
                match store.turn(run)? {
                    Some(turn) => turn.state != "running",
                    None => false,
                }
            };
            let active = self.slots().get(chat).and_then(|slot| slot.run.as_ref()).is_some_and(|active| active.turn == run);
            if finished && !active {
                return self.thread_value(run, true);
            }
            if Instant::now() >= deadline {
                return self.thread_value(run, false);
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    pub fn task_status(&self, task: &str) -> Result<Value> {
        let store = self.store();
        let delegation = if let Some(delegation) = store.delegation(task)? {
            Some(delegation)
        } else if let Some(delegation) = store.delegation_for_child(task)? {
            Some(delegation)
        } else {
            match store.chat(task)? {
                Some(chat) if chat.kind == "subagent" => store.delegation_for_child(&chat.id)?,
                _ => None,
            }
        };
        let Some(delegation) = delegation else {
            bail!("no task {task:?}");
        };
        let child = store.chat(&delegation.child_chat)?;
        let waiting = store
            .delegations(&delegation.child_chat)?
            .iter()
            .any(|child| matches!(child.status.as_str(), "queued" | "running"));
        let work_state = match delegation.status.as_str() {
            "queued" => "working",
            "running" if waiting => "waiting_for_children",
            "running" => "working",
            "done" if delegation.delivered => "done",
            "done" => "result_available",
            "cancelled" => "cancelled",
            _ => "failed",
        };
        let depth = child.as_ref().map_or(0, |chat| chat.depth);
        let agent = delegation
            .agent
            .clone()
            .or_else(|| child.as_ref().map(|chat| chat.agent.clone()))
            .unwrap_or_default();
        let model = delegation
            .model
            .clone()
            .or_else(|| child.as_ref().and_then(|chat| chat.model.clone()));
        let branch = child.as_ref().and_then(|chat| chat.branch.clone());
        let duration_ms = delegation.started.zip(delegation.ended).map(|(started, ended)| ended - started);
        let messages = store.messages_for_chat(&delegation.child_chat)?;
        let tokens: i64 = messages.iter().filter_map(|message| message.tokens).sum();
        let cost: f64 = messages.iter().filter_map(|message| message.cost).sum();
        Ok(json!({
            "task": &delegation.id,
            "thread": &delegation.child_chat,
            "status": &delegation.status,
            "work_state": work_state,
            "result": &delegation.result,
            "purpose": &delegation.purpose,
            "agent": agent,
            "model": model,
            "depth": depth,
            "branch": branch,
            "worktree": &delegation.worktree,
            "child_turn": &delegation.child_run,
            "message": &delegation.result_message,
            "delivered": delegation.delivered,
            "started": delegation.started,
            "ended": delegation.ended,
            "duration_ms": duration_ms,
            "tokens": tokens,
            "cost": cost,
        }))
    }

    pub fn thread_read(&self, chat: &str, view: &str, limit: usize, offset: usize) -> Result<Value> {
        let limit = if limit == 0 { 20 } else { limit.min(500) };
        let (thread, messages, children, delegations) = {
            let store = self.store();
            let thread = store.chat(chat)?.ok_or_else(|| anyhow!("no chat {chat:?}"))?;
            (thread, store.messages_for_chat(chat)?, store.children(chat)?, store.delegations(chat)?)
        };
        let result = messages
            .iter()
            .rev()
            .find(|message| message.role == "assistant")
            .map(message_text);
        let mut body = json!({
            "chat": thread,
            "state": self.state(chat)?,
            "result": result,
            "children": children,
            "delegations": delegations,
        });
        match view {
            "state" | "result" => {}
            "activity" => {
                let (activity, next) = activity_page(&messages, limit, offset);
                body["activity"] = Value::Array(activity);
                body["next"] = next;
            }
            _ => {
                let total = messages.len();
                let end = total.saturating_sub(offset);
                let start = end.saturating_sub(limit);
                let receipts: Vec<Value> = messages[start..end]
                    .iter()
                    .map(|message| {
                        json!({
                            "turn": message.turn,
                            "role": message.role,
                            "status": message.status,
                            "created": message.created,
                            "text": message_text(message),
                        })
                    })
                    .collect();
                body["messages"] = Value::Array(receipts);
                body["total"] = json!(total);
                body["next"] = if start > 0 { json!(total - start) } else { Value::Null };
            }
        }
        Ok(body)
    }

    pub fn transfer(self: &Arc<Self>, from: &str, to: Option<&str>, mode: &str, at: Option<&str>) -> Result<Chat> {
        let source = self.chat(from)?.ok_or_else(|| anyhow!("no chat {from:?}"))?;
        match mode {
            "fork" => {
                if let Some(turn_id) = at {
                    let turn = self.store().turn(turn_id)?.ok_or_else(|| anyhow!("no turn {turn_id:?}"))?;
                    if turn.chat != source.id {
                        bail!("turn {turn_id:?} is not in chat {from:?}");
                    }
                }
                let pack = {
                    let store = self.store();
                    context::build_at(
                        &store,
                        &source,
                        &source.agent,
                        source.model.as_deref(),
                        "",
                        self.settings.context_chars,
                        at,
                    )?
                };
                let title = format!("{} (fork)", source.title);
                let store = self.store();
                let new_chat = NewChat {
                    space: &source.space,
                    machine: source.machine.as_deref(),
                    title: &title,
                    agent: &source.agent,
                    model: source.model.as_deref(),
                    permission: source.permission.as_deref(),
                    effort: source.effort.as_deref(),
                    cwd: &source.cwd,
                };
                let chat = match (&source.parent_chat, &source.parent_turn) {
                    (Some(parent_chat), Some(parent_turn)) => {
                        store.create_subchat(new_chat, parent_chat, parent_turn, source.depth)?
                    }
                    _ => store.create_chat(new_chat)?,
                };
                store.set_chat_status(&chat.id, "idle")?;
                let turn = store.create_system_turn(&chat.id, &chat.agent, chat.model.as_deref())?;
                store.add_message(&turn.id, "system", &[Part::Text { text: pack.text.clone() }], "complete")?;
                store.save_handoff(NewHandoff {
                    chat: &chat.id,
                    from_agent: Some(&source.agent),
                    from_model: source.model.as_deref(),
                    to_agent: Some(&chat.agent),
                    to_model: chat.model.as_deref(),
                    text: &pack.text,
                })?;
                Ok(chat)
            }
            "merge_back" => {
                let target_id = to.ok_or_else(|| anyhow!("merge_back needs a target chat"))?;
                let text = {
                    let store = self.store();
                    store
                        .messages_for_chat(&source.id)?
                        .iter()
                        .rev()
                        .find(|message| message.role == "assistant")
                        .map(message_text)
                        .filter(|text| !text.is_empty())
                };
                let Some(text) = text else {
                    bail!("chat {from:?} has no reply to merge");
                };
                let store = self.store();
                let target = store.chat(target_id)?.ok_or_else(|| anyhow!("no chat {target_id:?}"))?;
                let turn = store.create_system_turn(&target.id, &target.agent, target.model.as_deref())?;
                store.add_message(&turn.id, "system", &[Part::Text { text: text.clone() }], "complete")?;
                store.save_handoff(NewHandoff {
                    chat: &target.id,
                    from_agent: Some(&source.agent),
                    from_model: source.model.as_deref(),
                    to_agent: Some(&target.agent),
                    to_model: target.model.as_deref(),
                    text: &text,
                })?;
                Ok(target)
            }
            other => bail!("unknown transfer mode {other:?}"),
        }
    }

    pub fn worktree_handoff(&self, chat: &str) -> Result<Chat> {
        if self.is_running(chat) {
            bail!("chat {chat:?} is running; stop it before moving it to a worktree");
        }
        let current = self.chat(chat)?.ok_or_else(|| anyhow!("no chat {chat:?}"))?;
        let created = worktree::create(&self.settings.worktrees, Path::new(&current.cwd), &slug(&current.title))?;
        let path = created.path.to_string_lossy().into_owned();
        let store = self.store();
        store.set_chat_worktree(chat, &path, &created.branch)?;
        store.chat(chat)?.ok_or_else(|| anyhow!("no chat {chat:?}"))
    }

    pub fn configure(
        &self,
        chat: &str,
        agent: Option<&str>,
        model: Option<&str>,
        permission: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Chat> {
        let store = self.store();
        let current = store.chat(chat)?.ok_or_else(|| anyhow!("no chat {chat:?}"))?;
        let agent = agent.unwrap_or(&current.agent);
        self.adapter(agent)?;
        store.update_chat(
            chat,
            agent,
            model.or(current.model.as_deref()),
            permission.or(current.permission.as_deref()),
            effort.or(current.effort.as_deref()),
        )?;
        store.chat(chat)?.ok_or_else(|| anyhow!("no chat {chat:?}"))
    }

    pub fn organize(
        &self,
        chat: &str,
        pinned: Option<bool>,
        archived: Option<bool>,
        settled: Option<bool>,
        unread: Option<bool>,
        snoozed_until: Option<i64>,
    ) -> Result<Chat> {
        self.store().organize_chat(chat, pinned, archived, settled, unread, snoozed_until)?;
        self.store().chat(chat)?.ok_or_else(|| anyhow!("no chat {chat:?}"))
    }

    pub fn agents(&self) -> Vec<Value> {
        self.adapters
            .iter()
            .map(|(key, agent)| {
                json!({
                    "key": key,
                    "name": agent.name(),
                    "installed": agent.installed().is_some(),
                    "models": agent.models(),
                    "steering": agent.supports_steering(),
                    "resume": agent.supports_resume(None, None),
                    "model_probe": agent.probes_models(),
                    "default_model": self.settings.default_models.get(key),
                    "efforts": agent.effort_levels(),
                })
            })
            .collect()
    }

    pub fn models(&self, agent: &str, refresh: bool) -> Result<Vec<String>> {
        let adapter = self.adapter(agent)?;
        if refresh
            && let Some(Ok(options)) = adapter.probe_models()
        {
            return Ok(options.into_iter().map(|option| option.id).collect());
        }
        Ok(adapter.models())
    }

    pub fn model_options(&self, agent: &str, refresh: bool) -> Result<Vec<ModelOption>> {
        let adapter = self.adapter(agent)?;
        if refresh
            && let Some(Ok(options)) = adapter.probe_models()
        {
            return Ok(options);
        }
        Ok(adapter.model_options())
    }

    pub fn search(&self, query: &str, limit: usize, include_subagents: bool) -> Result<Vec<FoundMessage>> {
        self.store().search_messages(query, limit, include_subagents)
    }

    pub fn search_threads(&self, query: &str, limit: usize, include_subagents: bool) -> Result<Vec<Chat>> {
        self.store().search_chats(query, limit, include_subagents)
    }

    pub fn shutdown(&self) {
        {
            let slots = self.slots();
            for slot in slots.values() {
                if let Some(run) = &slot.run {
                    run.cancel.store(true, Ordering::SeqCst);
                }
            }
        }
        let _ = self.store().recover();
    }

}
