use super::*;

pub(super) fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as i64)
}

pub(super) fn new_id(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{:x}-{:x}-{:x}", std::process::id(), now_ms(), seq)
}

fn json_col<T: DeserializeOwned>(row: &Row<'_>, index: usize) -> rusqlite::Result<T> {
    let text: String = row.get(index)?;
    serde_json::from_str(&text).map_err(|error| rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(error)))
}

fn json_opt_col<T: DeserializeOwned>(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<T>> {
    let text: Option<String> = row.get(index)?;
    text.map(|text| {
        serde_json::from_str(&text)
            .map_err(|error| rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(error)))
    })
    .transpose()
}

pub(super) fn chat_row(row: &Row<'_>) -> rusqlite::Result<Chat> {
    Ok(Chat {
        id: row.get(0)?,
        space: row.get(1)?,
        machine: row.get(2)?,
        title: row.get(3)?,
        agent: row.get(4)?,
        model: row.get(5)?,
        permission: row.get(6)?,
        effort: row.get(7)?,
        cwd: row.get(8)?,
        created: row.get(9)?,
        updated: row.get(10)?,
        archived: row.get::<_, i64>(11)? != 0,
        parent_chat: row.get(12)?,
        parent_turn: row.get(13)?,
        depth: row.get(14)?,
        kind: row.get(15)?,
        status: row.get(16)?,
        status_at: row.get(17)?,
        pinned: row.get::<_, i64>(18)? != 0,
        settled_at: row.get(19)?,
        unread: row.get::<_, i64>(20)? != 0,
        snoozed_until: row.get(21)?,
        branch: row.get(22)?,
    })
}

pub(super) fn turn_row(row: &Row<'_>) -> rusqlite::Result<Turn> {
    Ok(Turn {
        id: row.get(0)?,
        chat: row.get(1)?,
        idx: row.get(2)?,
        role: row.get(3)?,
        agent: row.get(4)?,
        model: row.get(5)?,
        created: row.get(6)?,
        state: row.get(7)?,
        context: json_opt_col(row, 8)?,
    })
}

pub(super) fn message_row(row: &Row<'_>) -> rusqlite::Result<Message> {
    message_row_at(row, 0)
}

pub(super) fn message_row_at(row: &Row<'_>, base: usize) -> rusqlite::Result<Message> {
    Ok(Message {
        id: row.get(base)?,
        turn: row.get(base + 1)?,
        role: row.get(base + 2)?,
        parts: json_col(row, base + 3)?,
        tokens: row.get(base + 4)?,
        cost: row.get(base + 5)?,
        status: row.get(base + 6)?,
        created: row.get(base + 7)?,
        consumed: row.get::<_, i64>(base + 8)? != 0,
    })
}

pub(super) fn session_row(row: &Row<'_>) -> rusqlite::Result<Session> {
    Ok(Session {
        id: row.get(0)?,
        chat: row.get(1)?,
        turn_start: row.get(2)?,
        agent: row.get(3)?,
        model: row.get(4)?,
        argv: json_col(row, 5)?,
        cwd: row.get(6)?,
        pid: row.get(7)?,
        state: row.get(8)?,
        started: row.get(9)?,
        ended: row.get(10)?,
        resume_token: row.get(11)?,
        context: json_opt_col(row, 12)?,
        error: row.get(13)?,
    })
}

pub(super) fn event_row(row: &Row<'_>) -> rusqlite::Result<Event> {
    Ok(Event {
        id: row.get(0)?,
        session: row.get(1)?,
        cursor: row.get(2)?,
        kind: row.get(3)?,
        payload: json_col(row, 4)?,
        created: row.get(5)?,
    })
}

pub(super) fn delegation_row(row: &Row<'_>) -> rusqlite::Result<Delegation> {
    Ok(Delegation {
        id: row.get(0)?,
        parent_chat: row.get(1)?,
        parent_turn: row.get(2)?,
        child_chat: row.get(3)?,
        purpose: row.get(4)?,
        created: row.get(5)?,
        agent: row.get(6)?,
        model: row.get(7)?,
        status: row.get(8)?,
        result: row.get(9)?,
        result_message: row.get(10)?,
        started: row.get(11)?,
        ended: row.get(12)?,
        isolation: row.get(13)?,
        worktree: row.get(14)?,
        client_request: row.get(15)?,
        child_run: row.get(16)?,
        context: row.get(17)?,
        delivered: row.get::<_, i64>(18)? != 0,
    })
}

pub(super) fn queued_row(row: &Row<'_>) -> rusqlite::Result<QueuedPrompt> {
    Ok(QueuedPrompt {
        id: row.get(0)?,
        chat: row.get(1)?,
        text: row.get(2)?,
        attachments: row.get(3)?,
        mode: row.get(4)?,
        created: row.get(5)?,
    })
}

pub(super) fn handoff_row(row: &Row<'_>) -> rusqlite::Result<Handoff> {
    Ok(Handoff {
        id: row.get(0)?,
        chat: row.get(1)?,
        from_agent: row.get(2)?,
        from_model: row.get(3)?,
        to_agent: row.get(4)?,
        to_model: row.get(5)?,
        text: row.get(6)?,
        chars: row.get(7)?,
        created: row.get(8)?,
    })
}

pub(super) fn attachment_row(row: &Row<'_>) -> rusqlite::Result<Attachment> {
    Ok(Attachment {
        id: row.get(0)?,
        chat: row.get(1)?,
        message: row.get(2)?,
        path: row.get(3)?,
        mime: row.get(4)?,
        bytes: row.get(5)?,
        created: row.get(6)?,
    })
}

pub(super) fn agent_setting_row(row: &Row<'_>) -> rusqlite::Result<AgentSetting> {
    Ok(AgentSetting {
        agent: row.get(0)?,
        model: row.get(1)?,
        permission: row.get(2)?,
        extra: json_col(row, 3)?,
    })
}

