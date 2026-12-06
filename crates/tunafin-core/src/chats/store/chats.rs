use super::*;

impl Store {
    pub fn create_chat(&self, chat: NewChat<'_>) -> Result<Chat> {
        self.insert_chat(chat, None, None, 0, "root", "idle")
    }

    pub fn create_subchat(
        &self,
        chat: NewChat<'_>,
        parent_chat: &str,
        parent_turn: &str,
        depth: i64,
    ) -> Result<Chat> {
        self.insert_chat(chat, Some(parent_chat), Some(parent_turn), depth, "subagent", "queued")
    }

    fn insert_chat(
        &self,
        chat: NewChat<'_>,
        parent_chat: Option<&str>,
        parent_turn: Option<&str>,
        depth: i64,
        kind: &str,
        status: &str,
    ) -> Result<Chat> {
        let now = now_ms();
        let chat = Chat {
            id: new_id("chat"),
            space: chat.space.to_owned(),
            machine: chat.machine.map(str::to_owned),
            title: chat.title.to_owned(),
            agent: chat.agent.to_owned(),
            model: chat.model.map(str::to_owned),
            permission: chat.permission.map(str::to_owned),
            effort: chat.effort.map(str::to_owned),
            cwd: chat.cwd.to_owned(),
            created: now,
            updated: now,
            archived: false,
            parent_chat: parent_chat.map(str::to_owned),
            parent_turn: parent_turn.map(str::to_owned),
            depth,
            kind: kind.to_owned(),
            status: status.to_owned(),
            status_at: now,
            pinned: false,
            settled_at: None,
            unread: false,
            snoozed_until: None,
            branch: None,
        };
        self.conn.execute(
            "INSERT INTO chat (id, space, machine, title, agent, model, permission, effort, cwd, created, updated, archived, parent_chat, parent_turn, depth, kind, status, status_at, pinned, settled_at, unread, snoozed_until, branch)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23)",
            params![
                &chat.id,
                &chat.space,
                chat.machine.as_deref(),
                &chat.title,
                &chat.agent,
                chat.model.as_deref(),
                chat.permission.as_deref(),
                chat.effort.as_deref(),
                &chat.cwd,
                chat.created,
                chat.updated,
                chat.archived as i64,
                chat.parent_chat.as_deref(),
                chat.parent_turn.as_deref(),
                chat.depth,
                &chat.kind,
                &chat.status,
                chat.status_at,
                chat.pinned as i64,
                chat.settled_at,
                chat.unread as i64,
                chat.snoozed_until,
                chat.branch.as_deref(),
            ],
        )?;
        Ok(chat)
    }

    pub fn chat(&self, id: &str) -> Result<Option<Chat>> {
        Ok(self
            .conn
            .query_row(&format!("SELECT {CHAT_COLUMNS} FROM chat WHERE id = ?1"), [id], chat_row)
            .optional()?)
    }

    pub fn chats(&self, include_archived: bool) -> Result<Vec<Chat>> {
        let sql = if include_archived {
            format!("SELECT {CHAT_COLUMNS} FROM chat ORDER BY updated DESC")
        } else {
            format!("SELECT {CHAT_COLUMNS} FROM chat WHERE archived = 0 ORDER BY updated DESC")
        };
        let mut stmt = self.conn.prepare(&sql)?;
        Ok(stmt.query_map([], chat_row)?.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn threads(&self, include_archived: bool) -> Result<Vec<Chat>> {
        let sql = if include_archived {
            format!("SELECT {CHAT_COLUMNS} FROM chat ORDER BY created, rowid")
        } else {
            format!("SELECT {CHAT_COLUMNS} FROM chat WHERE archived = 0 ORDER BY created, rowid")
        };
        let mut stmt = self.conn.prepare(&sql)?;
        Ok(stmt.query_map([], chat_row)?.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn children(&self, parent: &str) -> Result<Vec<Chat>> {
        let mut stmt =
            self.conn.prepare(&format!("SELECT {CHAT_COLUMNS} FROM chat WHERE parent_chat = ?1 ORDER BY created, rowid"))?;
        Ok(stmt.query_map([parent], chat_row)?.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn descendants(&self, parent: &str) -> Result<Vec<Chat>> {
        let mut stmt = self.conn.prepare(&format!(
            "WITH RECURSIVE tree(id) AS (
                 SELECT id FROM chat WHERE parent_chat = ?1
                 UNION ALL
                 SELECT chat.id FROM chat JOIN tree ON chat.parent_chat = tree.id
             )
             SELECT {CHAT_COLUMNS} FROM chat WHERE id IN (SELECT id FROM tree) ORDER BY depth, created, rowid"
        ))?;
        Ok(stmt.query_map([parent], chat_row)?.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn update_chat(
        &self,
        id: &str,
        agent: &str,
        model: Option<&str>,
        permission: Option<&str>,
        effort: Option<&str>,
    ) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE chat SET agent = ?2, model = ?3, permission = ?4, effort = ?5, updated = ?6 WHERE id = ?1",
            params![id, agent, model, permission, effort, now_ms()],
        )?;
        if changed == 0 {
            bail!("no chat {id:?}");
        }
        Ok(())
    }

    pub fn organize_chat(
        &self,
        id: &str,
        pinned: Option<bool>,
        archived: Option<bool>,
        settled: Option<bool>,
        unread: Option<bool>,
        snoozed_until: Option<i64>,
    ) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE chat SET pinned = COALESCE(?2, pinned), archived = COALESCE(?3, archived),
                 settled_at = CASE WHEN ?4 IS NULL THEN settled_at WHEN ?4 <> 0 THEN ?5 ELSE NULL END,
                 unread = COALESCE(?6, unread),
                 snoozed_until = CASE WHEN ?8 IS NULL THEN snoozed_until WHEN ?8 = 0 THEN NULL ELSE ?8 END,
                 updated = ?7
             WHERE id = ?1",
            params![
                id,
                pinned.map(i64::from),
                archived.map(i64::from),
                settled.map(i64::from),
                now_ms(),
                unread.map(i64::from),
                now_ms(),
                snoozed_until,
            ],
        )?;
        if changed == 0 {
            bail!("no chat {id:?}");
        }
        Ok(())
    }

    pub fn archive_chat(&self, id: &str, archived: bool) -> Result<()> {
        let changed = self
            .conn
            .execute("UPDATE chat SET archived = ?2, updated = ?3 WHERE id = ?1", params![id, archived as i64, now_ms()])?;
        if changed == 0 {
            bail!("no chat {id:?}");
        }
        Ok(())
    }

    pub fn set_chat_agent(&self, id: &str, agent: &str) -> Result<()> {
        self.set_chat_columns(id, "agent", Some(agent))
    }

    pub fn set_chat_model(&self, id: &str, model: Option<&str>) -> Result<()> {
        self.set_chat_columns(id, "model", model)
    }

    pub fn set_chat_permission(&self, id: &str, permission: Option<&str>) -> Result<()> {
        self.set_chat_columns(id, "permission", permission)
    }

    pub fn set_chat_effort(&self, id: &str, effort: Option<&str>) -> Result<()> {
        self.set_chat_columns(id, "effort", effort)
    }

    fn set_chat_columns(&self, id: &str, column: &str, value: Option<&str>) -> Result<()> {
        let sql = format!("UPDATE chat SET {column} = ?2, updated = ?3 WHERE id = ?1");
        let changed = self.conn.execute(&sql, params![id, value, now_ms()])?;
        if changed == 0 {
            bail!("no chat {id:?}");
        }
        Ok(())
    }

    pub fn set_chat_worktree(&self, id: &str, cwd: &str, branch: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE chat SET cwd = ?2, branch = ?3, updated = ?4 WHERE id = ?1",
            params![id, cwd, branch, now_ms()],
        )?;
        if changed == 0 {
            bail!("no chat {id:?}");
        }
        Ok(())
    }

    pub fn set_chat_branch(&self, id: &str, branch: &str) -> Result<()> {
        self.set_chat_columns(id, "branch", Some(branch))
    }

    pub fn set_chat_status(&self, id: &str, status: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE chat SET status = ?2, status_at = ?3 WHERE id = ?1",
            params![id, status, now_ms()],
        )?;
        if changed == 0 {
            bail!("no chat {id:?}");
        }
        Ok(())
    }

    pub fn create_turn(&self, chat: &str, role: &str, agent: Option<&str>, model: Option<&str>) -> Result<Turn> {
        self.insert_turn(chat, role, agent, model, "running")
    }

    pub fn create_system_turn(&self, chat: &str, agent: &str, model: Option<&str>) -> Result<Turn> {
        self.insert_turn(chat, "system", Some(agent), model, "done")
    }

    fn insert_turn(
        &self,
        chat: &str,
        role: &str,
        agent: Option<&str>,
        model: Option<&str>,
        state: &str,
    ) -> Result<Turn> {
        let mut turn = Turn {
            id: new_id("turn"),
            chat: chat.to_owned(),
            idx: 0,
            role: role.to_owned(),
            agent: agent.map(str::to_owned),
            model: model.map(str::to_owned),
            created: now_ms(),
            state: state.to_owned(),
            context: None,
        };
        turn.idx = self.conn.query_row(
            "INSERT INTO turn (id, chat, idx, role, agent, model, created, state)
             VALUES (?1, ?2, (SELECT COALESCE(MAX(idx), 0) + 1 FROM turn WHERE chat = ?2), ?3, ?4, ?5, ?6, ?7)
             RETURNING idx",
            params![&turn.id, &turn.chat, &turn.role, turn.agent.as_deref(), turn.model.as_deref(), turn.created, &turn.state],
            |row| row.get(0),
        )?;
        self.conn.execute("UPDATE chat SET updated = ?2 WHERE id = ?1", params![chat, turn.created])?;
        Ok(turn)
    }

    pub fn turn(&self, id: &str) -> Result<Option<Turn>> {
        Ok(self
            .conn
            .query_row(&format!("SELECT {TURN_COLUMNS} FROM turn WHERE id = ?1"), [id], turn_row)
            .optional()?)
    }

    pub fn set_turn_state(&self, id: &str, state: &str, context: Option<&Value>) -> Result<()> {
        let context = context.map(serde_json::to_string).transpose()?;
        let changed = self.conn.execute(
            "UPDATE turn SET state = ?2, context = COALESCE(?3, context) WHERE id = ?1",
            params![id, state, context],
        )?;
        if changed == 0 {
            bail!("no turn {id:?}");
        }
        Ok(())
    }

    pub fn add_message(&self, turn: &str, role: &str, parts: &[Part], status: &str) -> Result<Message> {
        let message = Message {
            id: new_id("message"),
            turn: turn.to_owned(),
            role: role.to_owned(),
            parts: parts.to_vec(),
            tokens: None,
            cost: None,
            status: status.to_owned(),
            created: now_ms(),
            consumed: false,
        };
        self.conn.execute(
            "INSERT INTO message (id, turn, role, parts, tokens, cost, status, created, consumed)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                &message.id,
                &message.turn,
                &message.role,
                serde_json::to_string(&message.parts)?,
                message.tokens,
                message.cost,
                &message.status,
                message.created,
                message.consumed as i64,
            ],
        )?;
        Ok(message)
    }

    pub fn update_message(
        &self,
        id: &str,
        parts: &[Part],
        tokens: Option<i64>,
        cost: Option<f64>,
        status: &str,
    ) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE message SET parts = ?2, tokens = ?3, cost = ?4, status = ?5 WHERE id = ?1",
            params![id, serde_json::to_string(parts)?, tokens, cost, status],
        )?;
        if changed == 0 {
            bail!("no message {id:?}");
        }
        Ok(())
    }

    pub fn delete_message(&self, id: &str) -> Result<()> {
        let changed = self.conn.execute("DELETE FROM message WHERE id = ?1", [id])?;
        if changed == 0 {
            bail!("no message {id:?}");
        }
        Ok(())
    }

    pub fn set_message_consumed(&self, id: &str, consumed: bool) -> Result<()> {
        let changed = self
            .conn
            .execute("UPDATE message SET consumed = ?2 WHERE id = ?1", params![id, consumed as i64])?;
        if changed == 0 {
            bail!("no message {id:?}");
        }
        Ok(())
    }

    pub fn messages_for_turn(&self, turn: &str) -> Result<Vec<Message>> {
        let mut stmt = self
            .conn
            .prepare(&format!("SELECT {MESSAGE_COLUMNS} FROM message WHERE turn = ?1 ORDER BY created, rowid"))?;
        Ok(stmt.query_map([turn], message_row)?.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn messages_for_chat(&self, chat: &str) -> Result<Vec<Message>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.id, m.turn, m.role, m.parts, m.tokens, m.cost, m.status, m.created, m.consumed
             FROM message m JOIN turn t ON t.id = m.turn
             WHERE t.chat = ?1 ORDER BY t.idx, m.created, m.rowid",
        )?;
        Ok(stmt.query_map([chat], message_row)?.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn search_messages(&self, query: &str, limit: usize, include_subagents: bool) -> Result<Vec<FoundMessage>> {
        let escaped = query.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self.conn.prepare(
            "SELECT t.chat, m.id, m.turn, m.role, m.parts, m.tokens, m.cost, m.status, m.created, m.consumed
             FROM message m JOIN turn t ON t.id = m.turn JOIN chat c ON c.id = t.chat
             WHERE m.parts LIKE ?1 ESCAPE '\\' AND (?3 = 1 OR c.kind <> 'subagent')
             ORDER BY m.created DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![format!("%{escaped}%"), limit, include_subagents as i64], |row| {
            Ok(FoundMessage { chat: row.get(0)?, message: message_row_at(row, 1)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn search_chats(&self, query: &str, limit: usize, include_subagents: bool) -> Result<Vec<Chat>> {
        let escaped = query.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {CHAT_COLUMNS} FROM chat
             WHERE title LIKE ?1 ESCAPE '\\' AND archived = 0 AND (?3 = 1 OR kind <> 'subagent')
             ORDER BY updated DESC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![format!("%{escaped}%"), limit, include_subagents as i64], chat_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn start_session(&self, session: NewSession<'_>) -> Result<Session> {
        let session = Session {
            id: new_id("session"),
            chat: session.chat.to_owned(),
            turn_start: session.turn.map(str::to_owned),
            agent: session.agent.to_owned(),
            model: session.model.map(str::to_owned),
            argv: session.argv.to_vec(),
            cwd: session.cwd.to_owned(),
            pid: session.pid.map(i64::from),
            state: "running".into(),
            started: now_ms(),
            ended: None,
            resume_token: None,
            context: session.context.cloned(),
            error: None,
        };
        self.conn.execute(
            "INSERT INTO session (id, chat, turn_start, agent, model, argv, cwd, pid, state, started, ended, resume_token, context, error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                &session.id,
                &session.chat,
                session.turn_start.as_deref(),
                &session.agent,
                session.model.as_deref(),
                serde_json::to_string(&session.argv)?,
                &session.cwd,
                session.pid,
                &session.state,
                session.started,
                session.ended,
                session.resume_token.as_deref(),
                session.context.as_ref().map(serde_json::to_string).transpose()?,
                session.error.as_deref(),
            ],
        )?;
        Ok(session)
    }

    pub fn end_session(&self, id: &str, state: &str, error: Option<&str>) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE session SET state = ?2, ended = ?3, error = ?4 WHERE id = ?1",
            params![id, state, now_ms(), error],
        )?;
        if changed == 0 {
            bail!("no session {id:?}");
        }
        Ok(())
    }

    pub fn set_resume_token(&self, id: &str, token: &str) -> Result<()> {
        let changed = self.conn.execute("UPDATE session SET resume_token = ?2 WHERE id = ?1", params![id, token])?;
        if changed == 0 {
            bail!("no session {id:?}");
        }
        Ok(())
    }

    pub fn session(&self, id: &str) -> Result<Option<Session>> {
        Ok(self
            .conn
            .query_row(&format!("SELECT {SESSION_COLUMNS} FROM session WHERE id = ?1"), [id], session_row)
            .optional()?)
    }

    pub fn latest_resume_token(&self, chat: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT resume_token FROM session
                 WHERE chat = ?1 AND resume_token IS NOT NULL ORDER BY started DESC LIMIT 1",
                [chat],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn sessions(&self, chat: &str) -> Result<Vec<Session>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {SESSION_COLUMNS} FROM session WHERE chat = ?1 ORDER BY started"
        ))?;
        Ok(stmt.query_map([chat], session_row)?.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn recover(&self) -> Result<Vec<Session>> {
        let tx = self.conn.unchecked_transaction()?;
        let running = {
            let mut stmt =
                tx.prepare(&format!("SELECT {SESSION_COLUMNS} FROM session WHERE state = 'running' ORDER BY started"))?;
            stmt.query_map([], session_row)?.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let now = now_ms();
        tx.execute("UPDATE session SET state = 'interrupted', ended = ?1 WHERE state = 'running'", [now])?;
        let mut chats: Vec<String> = running.iter().map(|session| session.chat.clone()).collect();
        chats.sort();
        chats.dedup();
        for chat in &chats {
            tx.execute(
                "UPDATE message SET status = 'interrupted'
                 WHERE status = 'streaming' AND turn IN (SELECT id FROM turn WHERE chat = ?1)",
                [chat.as_str()],
            )?;
        }
        tx.execute("UPDATE turn SET state = 'interrupted' WHERE state = 'running'", [])?;
        tx.execute("UPDATE chat SET status = 'interrupted', status_at = ?1 WHERE status = 'working'", [now])?;
        tx.execute(
            "UPDATE delegation SET status = 'interrupted', ended = ?1 WHERE status IN ('queued', 'running')",
            [now],
        )?;
        tx.commit()?;
        Ok(running)
    }

    pub fn append_event(&self, session: &str, kind: &str, payload: &Value) -> Result<i64> {
        Ok(self.conn.query_row(
            "INSERT INTO event (session, cursor, kind, payload, created)
             VALUES (?1, (SELECT COALESCE(MAX(cursor), 0) + 1 FROM event WHERE session = ?1), ?2, ?3, ?4)
             RETURNING cursor",
            params![session, kind, serde_json::to_string(payload)?, now_ms()],
            |row| row.get(0),
        )?)
    }

    pub fn append_events(&self, session: &str, events: &[(String, Value)]) -> Result<Vec<i64>> {
        let tx = self.conn.unchecked_transaction()?;
        let mut cursors = Vec::with_capacity(events.len());
        for (kind, payload) in events {
            cursors.push(tx.query_row(
                "INSERT INTO event (session, cursor, kind, payload, created)
                 VALUES (?1, (SELECT COALESCE(MAX(cursor), 0) + 1 FROM event WHERE session = ?1), ?2, ?3, ?4)
                 RETURNING cursor",
                params![session, kind, serde_json::to_string(payload)?, now_ms()],
                |row| row.get(0),
            )?);
        }
        tx.commit()?;
        Ok(cursors)
    }

    pub fn events(&self, session: &str, after: i64, limit: usize) -> Result<Vec<Event>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self.conn.prepare(
            "SELECT id, session, cursor, kind, payload, created FROM event
             WHERE session = ?1 AND cursor > ?2 ORDER BY cursor LIMIT ?3",
        )?;
        Ok(stmt.query_map(params![session, after, limit], event_row)?.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn chat_cursor(&self, chat: &str) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COALESCE(MAX(e.id), 0) FROM event e JOIN session s ON s.id = e.session WHERE s.chat = ?1",
            [chat],
            |row| row.get(0),
        )?)
    }

    pub fn chat_events(&self, chat: &str, after: i64, limit: usize) -> Result<Vec<Event>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self.conn.prepare(
            "SELECT e.id, e.session, e.cursor, e.kind, e.payload, e.created
             FROM event e JOIN session s ON s.id = e.session
             WHERE s.chat = ?1 AND e.id > ?2 ORDER BY e.id LIMIT ?3",
        )?;
        Ok(stmt.query_map(params![chat, after, limit], event_row)?.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn trim_events(&self, session: &str, keep: usize) -> Result<usize> {
        let keep = i64::try_from(keep).unwrap_or(i64::MAX);
        let cutoff: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(cursor), 0) - ?2 FROM event WHERE session = ?1",
            params![session, keep],
            |row| row.get(0),
        )?;
        if cutoff <= 0 {
            return Ok(0);
        }
        Ok(self
            .conn
            .execute("DELETE FROM event WHERE session = ?1 AND cursor <= ?2", params![session, cutoff])?)
    }

}
