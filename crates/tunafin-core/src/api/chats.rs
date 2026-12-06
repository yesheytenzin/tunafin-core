use super::*;
use crate::chats::{
    Chat, DelegateOptions, Delegation, Event, FoundMessage, Message, ModelOption, PromptReply, QueuedPrompt, Runtime,
    SettingsError,
};

async fn with_runtime<T: Send + 'static>(
    f: impl FnOnce(&Arc<Runtime>) -> Result<T, RpcError> + Send + 'static,
) -> Result<T, RpcError> {
    blocking(move || {
        let runtime = crate::chats::runtime().map_err(RpcError::internal)?;
        f(&runtime)
    })
    .await
}

fn chat_error(error: anyhow::Error) -> RpcError {
    let message = format!("{error:#}");
    if ["no chat ", "no turn ", "no task ", "no delegation "].iter().any(|prefix| message.starts_with(prefix)) {
        return RpcError::new("not_found", message, "list chats with chat.list");
    }
    if message.starts_with("no adapter for ")
        || message.contains(" is not installed")
        || message.starts_with("chat ")
        || message.starts_with("delegation depth limit")
        || message.starts_with("unknown transfer mode")
        || message.starts_with("merge_back needs")
    {
        return RpcError::invalid_params(message);
    }
    RpcError::internal(message)
}

pub(super) async fn chat_list(_: Ctx<'_>, p: ChatListParams) -> Result<Vec<Chat>, RpcError> {
    with_runtime(move |runtime| runtime.chats(p.include_archived).map_err(chat_error)).await
}

pub(super) async fn chat_get(_: Ctx<'_>, p: ChatIdParams) -> Result<Option<Chat>, RpcError> {
    with_runtime(move |runtime| runtime.chat(&p.id).map_err(chat_error)).await
}

pub(super) async fn chat_threads(_: Ctx<'_>, p: ChatListParams) -> Result<Vec<Chat>, RpcError> {
    with_runtime(move |runtime| runtime.threads(p.include_archived).map_err(chat_error)).await
}

pub(super) async fn chat_children(_: Ctx<'_>, p: ChatParams) -> Result<Vec<Chat>, RpcError> {
    with_runtime(move |runtime| runtime.children(&p.chat).map_err(chat_error)).await
}

pub(super) async fn chat_events(_: Ctx<'_>, p: ChatEventsParams) -> Result<Vec<Event>, RpcError> {
    with_runtime(move |runtime| runtime.events(&p.chat, p.after, p.limit).map_err(chat_error)).await
}

pub(super) async fn chat_messages(_: Ctx<'_>, p: ChatMessagesParams) -> Result<Vec<Message>, RpcError> {
    with_runtime(move |runtime| runtime.messages(&p.chat, p.limit).map_err(chat_error)).await
}

pub(super) async fn chat_state(_: Ctx<'_>, p: ChatParams) -> Result<serde_json::Value, RpcError> {
    with_runtime(move |runtime| runtime.state(&p.chat).map_err(chat_error)).await
}

pub(super) async fn chat_new(_: Ctx<'_>, p: ChatNewParams) -> Result<Chat, RpcError> {
    with_runtime(move |runtime| {
        runtime
            .new_chat_with(
                &p.space,
                p.machine.as_deref(),
                &p.title,
                p.agent.as_deref(),
                p.model.as_deref(),
                p.permission.as_deref(),
                &p.cwd,
            )
            .map_err(chat_error)
    })
    .await
}

pub(super) async fn chat_prompt(_: Ctx<'_>, p: ChatPromptParams) -> Result<PromptReply, RpcError> {
    with_runtime(move |runtime| {
        runtime
            .send(&p.chat, &p.text, &p.attachments, p.mode.as_deref().unwrap_or("auto"))
            .map_err(chat_error)
    })
    .await
}

pub(super) async fn chat_interrupt(_: Ctx<'_>, p: ChatParams) -> Result<bool, RpcError> {
    with_runtime(move |runtime| Ok(runtime.interrupt(&p.chat))).await
}

pub(super) async fn chat_cancel(_: Ctx<'_>, p: ChatCancelParams) -> Result<Vec<String>, RpcError> {
    with_runtime(move |runtime| runtime.cancel(&p.chat, p.descendants).map_err(chat_error)).await
}

pub(super) async fn chat_set_agent(_: Ctx<'_>, p: ChatAgentParams) -> Result<Chat, RpcError> {
    with_runtime(move |runtime| runtime.set_agent(&p.chat, &p.agent).map_err(chat_error)).await
}

pub(super) async fn chat_set_model(_: Ctx<'_>, p: ChatSetModelParams) -> Result<Chat, RpcError> {
    with_runtime(move |runtime| runtime.set_model(&p.chat, p.model.as_deref()).map_err(chat_error)).await
}

pub(super) async fn chat_set_permission(_: Ctx<'_>, p: ChatSetPermissionParams) -> Result<Chat, RpcError> {
    with_runtime(move |runtime| runtime.set_permission(&p.chat, p.permission.as_deref()).map_err(chat_error)).await
}

pub(super) async fn chat_set_effort(_: Ctx<'_>, p: ChatSetEffortParams) -> Result<Chat, RpcError> {
    with_runtime(move |runtime| runtime.set_effort(&p.chat, p.effort.as_deref()).map_err(chat_error)).await
}

pub(super) async fn chat_delegate(_: Ctx<'_>, p: ChatDelegateParams) -> Result<Chat, RpcError> {
    let isolation = p
        .isolation
        .or_else(|| p.worktree.filter(|worktree| *worktree).map(|_| "worktree".to_owned()));
    let options = DelegateOptions {
        agent: p.agent,
        model: p.model,
        permission: p.permission,
        isolation,
        context: p.context,
        client_request: p.client_request,
        title: p.title,
    };
    with_runtime(move |runtime| runtime.delegate(&p.parent_turn, &p.task, options).map_err(chat_error)).await
}

pub(super) async fn chat_delegate_many(_: Ctx<'_>, p: ChatDelegateManyParams) -> Result<Vec<Chat>, RpcError> {
    with_runtime(move |runtime| runtime.delegate_many(&p.parent_turn, p.tasks).map_err(chat_error)).await
}

pub(super) async fn chat_delegations(_: Ctx<'_>, p: ChatDelegationsParams) -> Result<Vec<Delegation>, RpcError> {
    with_runtime(move |runtime| runtime.delegations(p.parent.as_deref()).map_err(chat_error)).await
}

pub(super) async fn chat_task_status(_: Ctx<'_>, p: ChatTaskParams) -> Result<serde_json::Value, RpcError> {
    with_runtime(move |runtime| runtime.task_status(&p.task).map_err(chat_error)).await
}

pub(super) async fn chat_queue(_: Ctx<'_>, p: ChatParams) -> Result<Vec<QueuedPrompt>, RpcError> {
    with_runtime(move |runtime| runtime.queue(&p.chat).map_err(chat_error)).await
}

pub(super) async fn chat_unqueue(_: Ctx<'_>, p: ChatUnqueueParams) -> Result<bool, RpcError> {
    with_runtime(move |runtime| runtime.unqueue(&p.chat, &p.id).map_err(chat_error)).await
}

pub(super) async fn chat_wait(_: Ctx<'_>, p: ChatWaitParams) -> Result<serde_json::Value, RpcError> {
    with_runtime(move |runtime| runtime.wait(&p.chat, p.timeout_ms).map_err(chat_error)).await
}

pub(super) async fn chat_thread_wait(_: Ctx<'_>, p: ChatThreadWaitParams) -> Result<serde_json::Value, RpcError> {
    with_runtime(move |runtime| runtime.thread_wait(&p.chat, p.run.as_deref(), p.timeout_ms).map_err(chat_error)).await
}

pub(super) async fn chat_thread_read(_: Ctx<'_>, p: ChatThreadReadParams) -> Result<serde_json::Value, RpcError> {
    with_runtime(move |runtime| {
        runtime
            .thread_read(&p.chat, p.view.as_deref().unwrap_or_default(), p.limit.unwrap_or(0), p.offset)
            .map_err(chat_error)
    })
    .await
}

pub(super) async fn chat_transfer(_: Ctx<'_>, p: ChatTransferParams) -> Result<Chat, RpcError> {
    with_runtime(move |runtime| runtime.transfer(&p.from, p.to.as_deref(), &p.mode, p.at.as_deref()).map_err(chat_error))
        .await
}

pub(super) async fn chat_configure(_: Ctx<'_>, p: ChatConfigureParams) -> Result<Chat, RpcError> {
    with_runtime(move |runtime| {
        runtime
            .configure(
                &p.chat,
                p.agent.as_deref(),
                p.model.as_deref(),
                p.permission.as_deref(),
                p.effort.as_deref(),
            )
            .map_err(chat_error)
    })
    .await
}

pub(super) async fn chat_organize(_: Ctx<'_>, p: ChatOrganizeParams) -> Result<Chat, RpcError> {
    with_runtime(move |runtime| {
        runtime
            .organize(&p.chat, p.pinned, p.archived, p.settled, p.unread, p.snoozed_until)
            .map_err(chat_error)
    })
    .await
}

pub(super) async fn chat_agents(_: Ctx<'_>, _: Empty) -> Result<Vec<serde_json::Value>, RpcError> {
    with_runtime(|runtime| Ok(runtime.agents())).await
}

pub(super) async fn chat_models(_: Ctx<'_>, p: ChatModelsParams) -> Result<Vec<String>, RpcError> {
    with_runtime(move |runtime| runtime.models(&p.agent, p.refresh).map_err(chat_error)).await
}

pub(super) async fn chat_model_options(_: Ctx<'_>, p: ChatModelsParams) -> Result<Vec<ModelOption>, RpcError> {
    with_runtime(move |runtime| runtime.model_options(&p.agent, p.refresh).map_err(chat_error)).await
}

pub(super) async fn chat_search(_: Ctx<'_>, p: ChatSearchParams) -> Result<Vec<FoundMessage>, RpcError> {
    with_runtime(move |runtime| runtime.search(&p.query, p.limit, true).map_err(chat_error)).await
}

pub(super) async fn chat_set_settings(_: Ctx<'_>, p: ChatSetSettingsParams) -> Result<serde_json::Value, RpcError> {
    let result = tokio::task::spawn_blocking(move || crate::chats::set_settings(p.settings))
        .await
        .map_err(|error| RpcError::internal(error.to_string()))?;
    match result {
        Ok(value) => Ok(value),
        Err(SettingsError::Locked) => Err(RpcError::new(
            "conflict",
            "the chats runtime is already running; settings apply after a core restart",
            "restart the core to apply chat settings",
        )),
        Err(SettingsError::Invalid(message)) => Err(RpcError::invalid_params(message)),
    }
}

pub(super) async fn chat_import(_: Ctx<'_>, p: ChatImportParams) -> Result<ChatImportResult, RpcError> {
    with_runtime(move |runtime| {
        runtime
            .import(std::path::Path::new(&p.path))
            .map(|(imported, chats)| ChatImportResult { imported, chats })
            .map_err(|error| RpcError::invalid_params(format!("{error:#}")))
    })
    .await
}
