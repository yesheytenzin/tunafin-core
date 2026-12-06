use super::*;

impl Runtime {
    pub(super) fn adapter(&self, key: &str) -> Result<Arc<dyn Agent>> {
        self.adapters
            .get(key)
            .cloned()
            .ok_or_else(|| anyhow!("no adapter for {key:?}"))
    }

    pub(super) fn store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(super) fn slots(&self) -> std::sync::MutexGuard<'_, HashMap<String, Slot>> {
        self.slots.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(super) fn queue_locked(
        &self,
        slots: &mut HashMap<String, Slot>,
        chat: &str,
        text: &str,
        attachments: &[AttachmentRequest],
    ) -> Result<QueuedPrompt> {
        let value = serde_json::to_value(attachments)?;
        let queued = self.store().queue_prompt(chat, text, &value, "queue")?;
        slots.entry(chat.to_owned()).or_default().queued.push(queued.clone());
        Ok(queued)
    }

    fn start(self: &Arc<Self>, chat: &Chat, input: RunInput, delegation: Option<&str>) -> Result<Option<String>> {
        let mut slots = self.slots();
        if slots.get(&chat.id).is_some_and(|slot| slot.run.is_some()) {
            return Ok(None);
        }
        self.start_locked(&mut slots, chat, input, delegation).map(Some)
    }

    pub(super) fn start_locked(
        self: &Arc<Self>,
        slots: &mut HashMap<String, Slot>,
        chat: &Chat,
        input: RunInput,
        delegation: Option<&str>,
    ) -> Result<String> {
        let adapter = self.adapter(&chat.agent)?;
        let store = self.store();
        let last = store.sessions(&chat.id)?.into_iter().last();
        let history = store.messages_for_chat(&chat.id)?;
        let transcript = history.iter().any(|message| message.role == "user" || message.role == "assistant");
        let mut plan = Plan::Fresh;
        if transcript {
            let resume = !input.force_transfer && last.as_ref().is_some_and(|session| {
                session.agent == chat.agent
                    && adapter.supports_resume(session.model.as_deref(), chat.model.as_deref())
            });
            if resume
                && let Some(token) = store.latest_resume_token(&chat.id)?
            {
                plan = Plan::Resume(token);
            }
            if matches!(plan, Plan::Fresh) {
                plan = Plan::Transfer(context::build(
                    &store,
                    chat,
                    &chat.agent,
                    chat.model.as_deref(),
                    &input.text,
                    self.settings.context_chars,
                )?);
            }
        } else if input.force_transfer {
            plan = Plan::Transfer(context::build(
                &store,
                chat,
                &chat.agent,
                chat.model.as_deref(),
                &input.text,
                self.settings.context_chars,
            )?);
        }
        let resume = match &plan {
            Plan::Resume(token) => Some(token.clone()),
            Plan::Transfer(_) | Plan::Fresh => None,
        };
        if let Some(session) = &last
            && transcript
            && (session.agent != chat.agent || session.model != chat.model)
        {
            let chars = plan.chars();
            let text = if session.model != chat.model {
                format!(
                    "Model changed from {} to {} · context carried ({chars} chars)",
                    session.model.as_deref().unwrap_or("the default"),
                    chat.model.as_deref().unwrap_or("the default"),
                )
            } else {
                format!(
                    "Agent changed from {} to {} · context carried ({chars} chars)",
                    session.agent, chat.agent,
                )
            };
            let divider = store.create_system_turn(&chat.id, &chat.agent, chat.model.as_deref())?;
            store.add_message(&divider.id, "system", &[Part::Divider { text }], "complete")?;
        }
        let pending = store.pending_results(&chat.id)?;
        let mut prompt = String::new();
        if self.settings.preamble {
            prompt.push_str(PREAMBLE);
        }
        if !pending.is_empty() {
            prompt.push_str("Results from subagents you started:\n");
            for result in &pending {
                let title = store
                    .chat(&result.child_chat)
                    .ok()
                    .flatten()
                    .map_or_else(|| "Subagent".to_owned(), |chat| chat.title);
                prompt.push_str(&format!(
                    "- {title} ({}): {}\n",
                    result.status,
                    shorten(result.result.as_deref().unwrap_or("no reply"), 4000),
                ));
                store.deliver_delegation(&result.id)?;
            }
            prompt.push('\n');
        }
        if last.is_none() {
            for message in &history {
                if message.role != "system" {
                    continue;
                }
                for part in &message.parts {
                    if let Part::Text { text } = part {
                        prompt.push_str(text);
                        prompt.push('\n');
                    }
                }
            }
        }
        match &plan {
            Plan::Transfer(transfer) => prompt.push_str(&transfer.text),
            Plan::Resume(_) | Plan::Fresh => prompt.push_str(&input.text),
        }
        let turn = store.create_turn(&chat.id, "assistant", Some(&chat.agent), chat.model.as_deref())?;
        store.set_chat_status(&chat.id, "working")?;
        let mcp = self.write_mcp_config(&chat.id, &turn.id);
        let environment = vec![
            ("TUNAFIN_CHAT_ID".into(), chat.id.clone()),
            ("TUNAFIN_TURN_ID".into(), turn.id.clone()),
            ("TUNAFIN_DEPTH".into(), chat.depth.to_string()),
            ("TUNAFIN_PARENT_CHAT".into(), chat.parent_chat.clone().unwrap_or_default()),
        ];
        let permission = self.effective_permission(&store, chat)?;
        let request = TurnRequest {
            prompt,
            user_text: input.user_text.clone(),
            model: chat.model.clone(),
            permission,
            effort: chat.effort.clone(),
            resume,
            cwd: PathBuf::from(&chat.cwd),
            chat: chat.id.clone(),
            turn: turn.id.clone(),
            mcp_config: mcp.clone(),
            environment,
            context: Some(plan.json()),
        };
        if !input.attachments.is_empty() {
            let dir = self.settings.chats_dir.join(&chat.id);
            std::fs::create_dir_all(&dir).map_err(|error| anyhow!("{}: {error}", dir.display()))?;
        }
        for attachment in &input.attachments {
            store.add_attachment(
                &chat.id,
                Some(&turn.id),
                &attachment.path,
                attachment.mime.as_deref(),
                attachment.bytes,
            )?;
        }
        if let Some(id) = delegation {
            store.start_delegation(id)?;
            store.set_delegation_run(id, &turn.id)?;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let (steer, steer_rx) = mpsc::channel();
        let (started, _started) = mpsc::channel();
        slots.entry(chat.id.clone()).or_default().run = Some(Run {
            turn: turn.id.clone(),
            agent: chat.agent.clone(),
            model: chat.model.clone(),
            cancel: Arc::clone(&cancel),
            steer,
            input: input.clone(),
        });
        drop(store);
        let runtime = Arc::clone(self);
        let chat_id = chat.id.clone();
        let agent = adapter.clone();
        let path = self.path.clone();
        let timeout = self.settings.turn_timeout;
        let turn_id = turn.id.clone();
        let spawned_turn = turn_id.clone();
        std::thread::spawn(move || {
            let mut control = TurnControl { cancel, steer: steer_rx, started };
            let result = (|| -> Result<FinishedTurn> {
                let store = Store::open(&path)?;
                Supervisor::new(store).run(agent.as_ref(), &chat_id, &turn, &request, timeout, &mut control)
            })();
            runtime.finish_run(&chat_id, &spawned_turn, mcp, result);
        });
        Ok(turn_id)
    }

    fn effective_permission(&self, store: &Store, chat: &Chat) -> Result<Permission> {
        let Some(parent_id) = &chat.parent_chat else {
            return Ok(permission(chat.permission.as_deref()));
        };
        let Some(parent) = store.chat(parent_id)? else {
            return Ok(permission(chat.permission.as_deref()));
        };
        let requested = rank(chat.permission.as_deref());
        let limit = rank(parent.permission.as_deref());
        if requested > limit {
            return Ok(permission(parent.permission.as_deref()));
        }
        Ok(permission(chat.permission.as_deref()))
    }

    fn write_mcp_config(&self, chat: &str, turn: &str) -> Option<PathBuf> {
        if cfg!(test) || !self.settings.preamble {
            return None;
        }
        let mut command = match &self.settings.mcp_command {
            Some(command) => command.clone(),
            None => vec![std::env::current_exe().ok()?.to_string_lossy().into_owned()],
        };
        if command.is_empty() {
            return None;
        }
        let executable = command.remove(0);
        command.extend(["mcp".into(), "--thread".into(), chat.into(), "--run".into(), turn.into()]);
        let directory = self.settings.chats_dir.join("orchestrator");
        std::fs::create_dir_all(&directory).ok()?;
        let path = directory.join(format!("mcp-{turn}.json"));
        let config = json!({
            "mcpServers": {
                "tunafin": {
                    "command": executable,
                    "args": command,
                }
            }
        });
        let text = serde_json::to_vec_pretty(&config).ok()?;
        std::fs::write(&path, text).ok()?;
        Some(path)
    }

    pub(super) fn launch_delegation(
        self: &Arc<Self>,
        delegation: &Delegation,
        parent: &Chat,
    ) -> Result<()> {
        let child = self
            .store()
            .chat(&delegation.child_chat)?
            .ok_or_else(|| anyhow!("no chat {:?}", delegation.child_chat))?;
        let task = delegation.purpose.clone().unwrap_or_default();
        let text = if delegation.context.as_deref() == Some("transfer") {
            let pack = {
                let store = self.store();
                context::build(
                    &store,
                    parent,
                    &child.agent,
                    child.model.as_deref(),
                    &task,
                    self.settings.context_chars,
                )?
            };
            pack.text
        } else {
            task.clone()
        };
        let input = RunInput {
            text,
            user_text: Some(task),
            attachments: Vec::new(),
            force_transfer: false,
        };
        self.start(&child, input, Some(&delegation.id))?;
        Ok(())
    }

    fn kick_queued(self: &Arc<Self>, parent_id: &str) {
        let (next, running_children, running_total) = {
            let store = self.store();
            let Ok(delegations) = store.delegations(parent_id) else { return };
            let next = delegations.iter().find(|delegation| delegation.status == "queued").cloned();
            let running_children = delegations
                .iter()
                .filter(|delegation| delegation.status == "running")
                .count();
            let running_total = store
                .all_delegations()
                .map(|all| all.iter().filter(|delegation| delegation.status == "running").count())
                .unwrap_or(running_children);
            (next, running_children, running_total)
        };
        if running_children >= self.settings.max_children || running_total >= self.settings.max_total_children {
            return;
        }
        let Some(delegation) = next else { return };
        let Ok(Some(parent)) = self.chat(parent_id) else { return };
        let _ = self.launch_delegation(&delegation, &parent);
    }

    fn finish_run(
        self: &Arc<Self>,
        chat_id: &str,
        turn_id: &str,
        mcp: Option<PathBuf>,
        result: Result<FinishedTurn>,
    ) {
        if let Some(path) = &mcp {
            let _ = std::fs::remove_file(path);
        }
        let finished = match result {
            Ok(finished) => finished,
            Err(error) => {
                self.remove_run(chat_id, turn_id);
                self.mark_failed(chat_id, turn_id, &error);
                self.after_run(chat_id);
                return;
            }
        };
        if finished.resume_failed {
            let _ = self.store().set_turn_state(turn_id, "failed", None);
            let retry = self.remove_run(chat_id, turn_id).map(|input| RunInput {
                text: input.text,
                user_text: None,
                attachments: Vec::new(),
                force_transfer: true,
            });
            if let Some(retry) = retry
                && let Ok(Some(chat)) = self.chat(chat_id)
                && matches!(self.start(&chat, retry, None), Ok(Some(_)))
            {
                return;
            }
            let _ = self.store().set_chat_status(chat_id, "idle");
            self.after_run(chat_id);
            return;
        }
        {
            let store = self.store();
            let state = match finished.outcome {
                Outcome::Done => "done",
                Outcome::Failed => "failed",
                Outcome::Interrupted => "interrupted",
            };
            let _ = store.set_turn_state(turn_id, state, None);
            let _ = store.set_chat_status(chat_id, "idle");
            if let Ok(Some(delegation)) = store.delegation_for_child(chat_id) {
                let status = match finished.outcome {
                    Outcome::Done => "done",
                    Outcome::Failed => "failed",
                    Outcome::Interrupted => "interrupted",
                };
                let text = finished
                    .message
                    .as_ref()
                    .map(message_text)
                    .filter(|text| !text.is_empty())
                    .or_else(|| finished.session.error.clone());
                let _ = store.finish_delegation(
                    &delegation.id,
                    status,
                    text.as_deref(),
                    finished.message.as_ref().map(|message| message.id.as_str()),
                );
            }
        }
        self.remove_run(chat_id, turn_id);
        self.after_run(chat_id);
    }

    fn remove_run(&self, chat_id: &str, turn_id: &str) -> Option<RunInput> {
        let mut slots = self.slots();
        let slot = slots.get_mut(chat_id)?;
        if slot.run.as_ref().is_none_or(|run| run.turn != turn_id) {
            return None;
        }
        let run = slot.run.take()?;
        if slot.queued.is_empty() {
            slots.remove(chat_id);
        }
        Some(run.input)
    }

    fn mark_failed(&self, chat_id: &str, turn_id: &str, error: &anyhow::Error) {
        let store = self.store();
        let message = format!("{error:#}");
        let _ = store.set_turn_state(turn_id, "failed", None);
        let _ = store.set_chat_status(chat_id, "idle");
        if let Ok(sessions) = store.sessions(chat_id)
            && let Some(session) = sessions
                .iter()
                .find(|session| session.turn_start.as_deref() == Some(turn_id) && session.state == "running")
        {
            let _ = store.end_session(&session.id, "failed", Some(&message));
        }
        if let Ok(Some(delegation)) = store.delegation_for_child(chat_id) {
            let _ = store.finish_delegation(&delegation.id, "failed", Some(&message), None);
        }
    }

    fn after_run(self: &Arc<Self>, chat_id: &str) {
        let Ok(Some(chat)) = self.chat(chat_id) else { return };
        if let Some(parent) = chat.parent_chat.clone() {
            self.wake_parent(&parent);
            self.kick_queued(&parent);
        }
        self.drain_queue(&chat);
    }

    fn wake_parent(self: &Arc<Self>, parent_id: &str) {
        if !self.settings.auto_wake || self.is_running(parent_id) {
            return;
        }
        let prepared = {
            let store = self.store();
            let Ok(pending) = store.pending_results(parent_id) else { return };
            let pending: Vec<Delegation> = pending
                .into_iter()
                .filter(|delegation| !matches!(delegation.status.as_str(), "interrupted" | "cancelled"))
                .collect();
            if pending.is_empty() {
                return;
            }
            let Ok(Some(parent)) = store.chat(parent_id) else { return };
            let mut dividers = Vec::new();
            let mut text = String::new();
            for result in &pending {
                let title = store
                    .chat(&result.child_chat)
                    .ok()
                    .flatten()
                    .map_or_else(|| "Subagent".to_owned(), |chat| chat.title);
                dividers.push(format!("Subagent {title} finished"));
                text.push_str(&format!(
                    "Subagent {title} finished.\nTask: {}\nResult: {}\n\n",
                    result.purpose.as_deref().unwrap_or(""),
                    shorten(result.result.as_deref().unwrap_or("no reply"), 4000),
                ));
                if store.deliver_delegation(&result.id).is_err() {
                    return;
                }
            }
            let Ok(turn) = store.create_system_turn(&parent.id, &parent.agent, parent.model.as_deref()) else {
                return;
            };
            for divider in dividers {
                if store
                    .add_message(&turn.id, "system", &[Part::Divider { text: divider }], "complete")
                    .is_err()
                {
                    return;
                }
            }
            Some((parent, text))
        };
        if let Some((parent, text)) = prepared {
            let input = RunInput { text, user_text: Some(String::new()), attachments: Vec::new(), force_transfer: false };
            let _ = self.start(&parent, input, None);
        }
    }

    fn drain_queue(self: &Arc<Self>, chat: &Chat) {
        let next = {
            let store = self.store();
            match store.take_queued(&chat.id) {
                Ok(next) => next,
                Err(_) => return,
            }
        };
        let Some(next) = next else { return };
        if let Some(slot) = self.slots().get_mut(&chat.id) {
            slot.queued.retain(|prompt| prompt.id != next.id);
        }
        let attachments = serde_json::from_str::<Vec<AttachmentRequest>>(&next.attachments).unwrap_or_default();
        let input = RunInput {
            text: next.text.clone(),
            user_text: Some(next.text.clone()),
            attachments,
            force_transfer: false,
        };
        let started = self.start(chat, input, None);
        if !matches!(started, Ok(Some(_))) {
            let attachments = serde_json::from_str::<Value>(&next.attachments).unwrap_or_else(|_| json!([]));
            let _ = self.store().queue_prompt(&chat.id, &next.text, &attachments, &next.mode);
        }
    }

    pub(super) fn wait_value(&self, chat: &str, ended: bool) -> Result<Value> {
        let (status, outcome, result) = {
            let store = self.store();
            let status = store.chat(chat)?.map_or_else(|| "idle".into(), |chat| chat.status);
            let outcome = store.sessions(chat)?.last().and_then(|session| match session.state.as_str() {
                "done" | "failed" | "interrupted" | "cancelled" => Some(session.state.clone()),
                _ => None,
            });
            let result = store
                .messages_for_chat(chat)?
                .iter()
                .rev()
                .find(|message| message.role == "assistant")
                .map(message_text);
            (status, outcome, result)
        };
        Ok(json!({
            "ended": ended,
            "status": status,
            "result": result,
            "outcome": outcome,
        }))
    }

    pub(super) fn thread_value(&self, run: &str, ended: bool) -> Result<Value> {
        let store = self.store();
        let state = store.turn(run)?.map_or_else(|| "running".into(), |turn| turn.state);
        let result = store
            .messages_for_turn(run)?
            .iter()
            .rev()
            .find(|message| message.role == "assistant")
            .map(message_text);
        let outcome = match state.as_str() {
            "done" | "failed" | "interrupted" | "cancelled" => Some(state.clone()),
            _ => None,
        };
        Ok(json!({
            "ended": ended,
            "next": !ended,
            "status": state,
            "result": result,
            "outcome": outcome,
        }))
    }
}

pub(super) fn activity_page(messages: &[Message], limit: usize, offset: usize) -> (Vec<Value>, Value) {
    let mut turns: Vec<Value> = Vec::new();
    let mut index: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for message in messages {
        let text = message_text(message);
        match index.get(message.turn.as_str()) {
            Some(&at) => {
                turns[at]["messages"] = json!(turns[at]["messages"].as_u64().unwrap_or(0) + 1);
                turns[at]["role"] = json!(message.role);
                turns[at]["status"] = json!(message.status);
            }
            None => {
                index.insert(message.turn.as_str(), turns.len());
                turns.push(json!({
                    "turn": message.turn,
                    "role": message.role,
                    "status": message.status,
                    "created": message.created,
                    "messages": 1,
                    "preview": text.chars().take(200).collect::<String>(),
                }));
            }
        }
    }
    turns.reverse();
    let total = turns.len();
    let end = (offset + limit).min(total);
    let page = if offset < total { turns[offset..end].to_vec() } else { Vec::new() };
    let next = if end < total { json!(end) } else { Value::Null };
    (page, next)
}

pub(super) fn message_text(message: &Message) -> String {
    let mut parts = Vec::new();
    for part in &message.parts {
        if let Part::Text { text } = part {
            parts.push(text.as_str());
        }
    }
    parts.join("\n\n").trim().to_owned()
}

pub(super) fn display_text(text: &str, attachments: &[AttachmentRequest]) -> String {
    let mut display = text.to_owned();
    if !attachments.is_empty() {
        display.push_str("\n\nAttached files:\n");
        for attachment in attachments {
            display.push_str("- ");
            display.push_str(&attachment.path);
            display.push('\n');
        }
    }
    display
}

fn shorten(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(limit).collect();
    out.push('…');
    out
}

pub(super) fn permission(value: Option<&str>) -> Permission {
    match value {
        Some("plan") => Permission::Plan,
        Some("accept_edits" | "acceptEdits") => Permission::AcceptEdits,
        Some("full_access" | "bypass" | "bypass_permissions" | "bypassPermissions") => Permission::Bypass,
        _ => Permission::Ask,
    }
}

pub(super) fn rank(value: Option<&str>) -> u8 {
    match value {
        Some("plan") => 0,
        Some("accept_edits" | "acceptEdits") => 2,
        Some("full_access" | "bypass" | "bypass_permissions" | "bypassPermissions") => 3,
        _ => 1,
    }
}

pub(super) fn slug(task: &str) -> String {
    let mut slug = String::new();
    let mut dash = false;
    for character in task.chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character.to_ascii_lowercase());
            dash = false;
        } else if !dash {
            slug.push('-');
            dash = true;
        }
    }
    let slug: String = slug.trim_matches('-').chars().take(40).collect();
    let slug = slug.trim_end_matches('-').to_owned();
    if slug.is_empty() { "task".into() } else { slug }
}

