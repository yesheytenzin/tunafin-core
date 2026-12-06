use super::*;

impl Store {
    pub fn create_delegation(&self, d: NewDelegation<'_>) -> Result<Delegation> {
        let delegation = Delegation {
            id: new_id("delegation"),
            parent_chat: d.parent_chat.to_owned(),
            parent_turn: d.parent_turn.to_owned(),
            child_chat: d.child_chat.to_owned(),
            purpose: d.purpose.map(str::to_owned),
            created: now_ms(),
            agent: d.agent.map(str::to_owned),
            model: d.model.map(str::to_owned),
            status: d.status.to_owned(),
            result: None,
            result_message: None,
            started: None,
            ended: None,
            isolation: d.isolation.map(str::to_owned),
            worktree: None,
            client_request: d.client_request.map(str::to_owned),
            child_run: None,
            context: d.context.map(str::to_owned),
            delivered: false,
        };
        self.conn.execute(
            "INSERT INTO delegation (id, parent_chat, parent_turn, child_chat, purpose, created, agent, model, status, result, result_message, started, ended, isolation, worktree, client_request, child_run, context, delivered)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
            params![
                &delegation.id,
                &delegation.parent_chat,
                &delegation.parent_turn,
                &delegation.child_chat,
                delegation.purpose.as_deref(),
                delegation.created,
                delegation.agent.as_deref(),
                delegation.model.as_deref(),
                &delegation.status,
                delegation.result.as_deref(),
                delegation.result_message.as_deref(),
                delegation.started,
                delegation.ended,
                delegation.isolation.as_deref(),
                delegation.worktree.as_deref(),
                delegation.client_request.as_deref(),
                delegation.child_run.as_deref(),
                delegation.context.as_deref(),
                delegation.delivered as i64,
            ],
        )?;
        Ok(delegation)
    }

    pub fn delegation(&self, id: &str) -> Result<Option<Delegation>> {
        Ok(self
            .conn
            .query_row(&format!("SELECT {DELEGATION_COLUMNS} FROM delegation WHERE id = ?1"), [id], delegation_row)
            .optional()?)
    }

    pub fn delegation_by_request(&self, parent_turn: &str, client_request: &str) -> Result<Option<Delegation>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {DELEGATION_COLUMNS} FROM delegation WHERE parent_turn = ?1 AND client_request = ?2"
                ),
                params![parent_turn, client_request],
                delegation_row,
            )
            .optional()?)
    }

    pub fn delegation_for_child(&self, child_chat: &str) -> Result<Option<Delegation>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {DELEGATION_COLUMNS} FROM delegation WHERE child_chat = ?1 ORDER BY created DESC, rowid DESC LIMIT 1"
                ),
                [child_chat],
                delegation_row,
            )
            .optional()?)
    }

    pub fn delegations(&self, parent_chat: &str) -> Result<Vec<Delegation>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {DELEGATION_COLUMNS} FROM delegation WHERE parent_chat = ?1 ORDER BY created"
        ))?;
        Ok(stmt.query_map([parent_chat], delegation_row)?.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn all_delegations(&self) -> Result<Vec<Delegation>> {
        let mut stmt =
            self.conn.prepare(&format!("SELECT {DELEGATION_COLUMNS} FROM delegation ORDER BY created"))?;
        Ok(stmt.query_map([], delegation_row)?.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn start_delegation(&self, id: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE delegation SET status = 'running', started = ?2 WHERE id = ?1",
            params![id, now_ms()],
        )?;
        if changed == 0 {
            bail!("no delegation {id:?}");
        }
        Ok(())
    }

    pub fn set_delegation_run(&self, id: &str, run: &str) -> Result<()> {
        let changed = self
            .conn
            .execute("UPDATE delegation SET child_run = ?2 WHERE id = ?1", params![id, run])?;
        if changed == 0 {
            bail!("no delegation {id:?}");
        }
        Ok(())
    }

    pub fn finish_delegation(
        &self,
        id: &str,
        status: &str,
        result: Option<&str>,
        result_message: Option<&str>,
    ) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE delegation SET status = ?2, result = ?3, result_message = ?4, ended = ?5, delivered = 0 WHERE id = ?1",
            params![id, status, result, result_message, now_ms()],
        )?;
        if changed == 0 {
            bail!("no delegation {id:?}");
        }
        Ok(())
    }

    pub fn set_delegation_worktree(&self, id: &str, worktree: &str) -> Result<()> {
        let changed = self
            .conn
            .execute("UPDATE delegation SET worktree = ?2 WHERE id = ?1", params![id, worktree])?;
        if changed == 0 {
            bail!("no delegation {id:?}");
        }
        Ok(())
    }

    pub fn pending_results(&self, parent_chat: &str) -> Result<Vec<Delegation>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {DELEGATION_COLUMNS} FROM delegation
             WHERE parent_chat = ?1 AND delivered = 0 AND status NOT IN ('queued', 'running') ORDER BY created"
        ))?;
        Ok(stmt.query_map([parent_chat], delegation_row)?.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn deliver_delegation(&self, id: &str) -> Result<()> {
        let changed = self.conn.execute("UPDATE delegation SET delivered = 1 WHERE id = ?1", [id])?;
        if changed == 0 {
            bail!("no delegation {id:?}");
        }
        Ok(())
    }

    pub fn queue_prompt(&self, chat: &str, text: &str, attachments: &Value, mode: &str) -> Result<QueuedPrompt> {
        let prompt = QueuedPrompt {
            id: new_id("queued"),
            chat: chat.to_owned(),
            text: text.to_owned(),
            attachments: serde_json::to_string(attachments)?,
            mode: mode.to_owned(),
            created: now_ms(),
        };
        self.conn.execute(
            "INSERT INTO queued_prompt (id, chat, text, attachments, mode, created)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![&prompt.id, &prompt.chat, &prompt.text, &prompt.attachments, &prompt.mode, prompt.created],
        )?;
        Ok(prompt)
    }

    pub fn queued(&self, chat: &str) -> Result<Vec<QueuedPrompt>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, chat, text, attachments, mode, created FROM queued_prompt
             WHERE chat = ?1 ORDER BY created, rowid",
        )?;
        Ok(stmt.query_map([chat], queued_row)?.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn take_queued(&self, chat: &str) -> Result<Option<QueuedPrompt>> {
        let tx = self.conn.unchecked_transaction()?;
        let prompt = tx
            .query_row(
                "SELECT id, chat, text, attachments, mode, created FROM queued_prompt
                 WHERE chat = ?1 ORDER BY created, rowid LIMIT 1",
                [chat],
                queued_row,
            )
            .optional()?;
        if let Some(prompt) = &prompt {
            tx.execute("DELETE FROM queued_prompt WHERE id = ?1", [&prompt.id])?;
        }
        tx.commit()?;
        Ok(prompt)
    }

    pub fn remove_queued(&self, id: &str) -> Result<bool> {
        Ok(self.conn.execute("DELETE FROM queued_prompt WHERE id = ?1", [id])? > 0)
    }

    pub fn save_handoff(&self, h: NewHandoff<'_>) -> Result<Handoff> {
        let handoff = Handoff {
            id: new_id("handoff"),
            chat: h.chat.to_owned(),
            from_agent: h.from_agent.map(str::to_owned),
            from_model: h.from_model.map(str::to_owned),
            to_agent: h.to_agent.map(str::to_owned),
            to_model: h.to_model.map(str::to_owned),
            text: h.text.to_owned(),
            chars: h.text.chars().count() as i64,
            created: now_ms(),
        };
        self.conn.execute(
            "INSERT INTO handoff (id, chat, from_agent, from_model, to_agent, to_model, text, chars, created)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                &handoff.id,
                &handoff.chat,
                handoff.from_agent.as_deref(),
                handoff.from_model.as_deref(),
                handoff.to_agent.as_deref(),
                handoff.to_model.as_deref(),
                &handoff.text,
                handoff.chars,
                handoff.created,
            ],
        )?;
        Ok(handoff)
    }

    pub fn latest_handoff(&self, chat: &str) -> Result<Option<Handoff>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, chat, from_agent, from_model, to_agent, to_model, text, chars, created
                 FROM handoff WHERE chat = ?1 ORDER BY created DESC, rowid DESC LIMIT 1",
                [chat],
                handoff_row,
            )
            .optional()?)
    }

    pub fn add_attachment(
        &self,
        chat: &str,
        message: Option<&str>,
        path: &str,
        mime: Option<&str>,
        bytes: i64,
    ) -> Result<Attachment> {
        let attachment = Attachment {
            id: new_id("attachment"),
            chat: chat.to_owned(),
            message: message.map(str::to_owned),
            path: path.to_owned(),
            mime: mime.map(str::to_owned),
            bytes,
            created: now_ms(),
        };
        self.conn.execute(
            "INSERT INTO attachment (id, chat, message, path, mime, bytes, created)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                &attachment.id,
                &attachment.chat,
                attachment.message.as_deref(),
                &attachment.path,
                attachment.mime.as_deref(),
                attachment.bytes,
                attachment.created,
            ],
        )?;
        Ok(attachment)
    }

    pub fn attachments(&self, chat: &str) -> Result<Vec<Attachment>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, chat, message, path, mime, bytes, created FROM attachment
             WHERE chat = ?1 ORDER BY created, rowid",
        )?;
        Ok(stmt.query_map([chat], attachment_row)?.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn set_agent_setting(
        &self,
        agent: &str,
        model: Option<&str>,
        permission: Option<&str>,
        extra: &Value,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO agent_setting (agent, model, permission, extra) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(agent) DO UPDATE SET model = excluded.model, permission = excluded.permission, extra = excluded.extra",
            params![agent, model, permission, serde_json::to_string(extra)?],
        )?;
        Ok(())
    }

    pub fn agent_setting(&self, agent: &str) -> Result<Option<AgentSetting>> {
        Ok(self
            .conn
            .query_row(
                "SELECT agent, model, permission, extra FROM agent_setting WHERE agent = ?1",
                [agent],
                agent_setting_row,
            )
            .optional()?)
    }
}

