use super::store::{Chat, Message, Part, Store};
use anyhow::Result;

pub struct Transfer {
    pub text: String,
    pub chars: usize,
    pub truncated: bool,
}

const HEADING: &str = "The person's new message:";
const SEP: &str = "\n\n";

pub fn build(
    store: &Store,
    chat: &Chat,
    to_agent: &str,
    to_model: Option<&str>,
    new_text: &str,
    budget: usize,
) -> Result<Transfer> {
    build_at(store, chat, to_agent, to_model, new_text, budget, None)
}

pub fn build_at(
    store: &Store,
    chat: &Chat,
    _to_agent: &str,
    _to_model: Option<&str>,
    new_text: &str,
    budget: usize,
    until_turn: Option<&str>,
) -> Result<Transfer> {
    let mut messages = store.messages_for_chat(&chat.id)?;
    if let Some(turn) = until_turn
        && let Some(last) = messages.iter().rposition(|message| message.turn == turn)
    {
        messages.truncate(last + 1);
    }
    let mut blocks: Vec<(bool, String)> = Vec::new();
    for message in messages {
        let is_user = message.role == "user";
        if is_user && !new_text.is_empty() && message_text(&message) == new_text {
            continue;
        }
        if let Some(block) = block(&message) {
            blocks.push((is_user, block));
        }
    }

    let ending = format!("{HEADING}\n{new_text}");
    let ending_chars = char_count(&ending);
    let n = blocks.len();
    let lengths: Vec<usize> = blocks.iter().map(|(_, block)| char_count(block)).collect();
    let suffix = suffix_lengths(&lengths);
    let full = if n == 0 {
        ending_chars
    } else {
        suffix[0] + SEP.len() * (n - 1) + SEP.len() + ending_chars
    };

    if budget == 0 || full <= budget {
        let transcript = blocks.iter().map(|(_, block)| block.as_str()).collect::<Vec<_>>().join(SEP);
        let text = if transcript.is_empty() { ending } else { format!("{transcript}{SEP}{ending}") };
        return Ok(Transfer { chars: text.chars().count(), text, truncated: false });
    }

    let anchor = blocks.iter().position(|(is_user, _)| *is_user);
    let mut keep_from = n;
    let mut dropped = 0;
    let first = anchor.map_or(1, |index| index + 1);
    for candidate in first..=n {
        let omitted = if anchor.is_some() { candidate - 1 } else { candidate };
        let marker = omitted_message(omitted);
        let chosen = usize::from(anchor.is_some()) + (n - candidate) + 1;
        let used = anchor.map_or(0, |index| lengths[index])
            + suffix[candidate]
            + char_count(&marker)
            + SEP.len() * (chosen - 1)
            + SEP.len()
            + ending_chars;
        if used <= budget {
            keep_from = candidate;
            dropped = omitted;
            break;
        }
        if candidate == n {
            keep_from = n;
            dropped = omitted;
        }
    }

    let marker = omitted_message(dropped);
    let mut parts: Vec<&str> = Vec::new();
    if let Some(index) = anchor {
        parts.push(&blocks[index].1);
    }
    if dropped > 0 {
        parts.push(&marker);
    }
    parts.extend(blocks[keep_from..].iter().map(|(_, block)| block.as_str()));
    let transcript = parts.join(SEP);
    let text = if transcript.is_empty() { ending } else { format!("{transcript}{SEP}{ending}") };
    let chars = text.chars().count();
    Ok(Transfer { text, chars, truncated: dropped > 0 })
}

fn suffix_lengths(lengths: &[usize]) -> Vec<usize> {
    let mut suffix = vec![0; lengths.len() + 1];
    for index in (0..lengths.len()).rev() {
        suffix[index] = suffix[index + 1] + lengths[index];
    }
    suffix
}

fn omitted_message(count: usize) -> String {
    format!("[... {count} earlier messages omitted]")
}

fn char_count(text: &str) -> usize {
    text.chars().count()
}

fn message_text(message: &Message) -> String {
    message
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn block(message: &Message) -> Option<String> {
    let label = match message.role.as_str() {
        "user" => "User",
        "assistant" => "Assistant",
        _ => return None,
    };
    let mut lines = Vec::new();
    for part in &message.parts {
        match part {
            Part::Text { text } if !text.trim().is_empty() => lines.push(text.clone()),
            Part::Tool { name, input, output, .. } => lines.push(format!(
                "[tool {name}] {} -> {}",
                summary(input),
                output.as_ref().map(summary).unwrap_or_else(|| "(none)".into())
            )),
            Part::Diff { path, .. } => lines.push(format!("[diff {path}]")),
            Part::File { path, .. } => lines.push(format!("[file {path}]")),
            _ => {}
        }
    }
    (!lines.is_empty()).then(|| format!("{label}:\n{}", lines.join("\n")))
}

fn summary(value: &serde_json::Value) -> String {
    let text = value.to_string();
    if char_count(&text) <= 120 {
        text
    } else {
        let mut shortened: String = text.chars().take(117).collect();
        shortened.push_str("...");
        shortened
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chats::store::NewChat;
    use serde_json::json;

    fn fixture() -> (Store, Chat) {
        let store = Store::open_in_memory().unwrap();
        let chat = store
            .create_chat(NewChat {
                space: "space".into(),
                machine: None,
                title: "chat".into(),
                agent: "claude".into(),
                model: None,
                permission: Some("ask"),
                effort: None,
                cwd: "/work",
            })
            .unwrap();
        (store, chat)
    }

    fn say(store: &Store, chat: &Chat, role: &str, parts: Vec<Part>) {
        let turn = store.create_turn(&chat.id, "chat", Some("claude"), None).unwrap();
        store.add_message(&turn.id, role, &parts, "done").unwrap();
    }

    #[test]
    fn includes_tools_files_and_diffs() {
        let (store, chat) = fixture();
        say(&store, &chat, "user", vec![Part::Text { text: "hello".into() }]);
        say(
            &store,
            &chat,
            "assistant",
            vec![
                Part::Text { text: "working".into() },
                Part::Tool {
                    name: "Read".into(),
                    call_id: Some("call-1".into()),
                    input: json!({"path": "src/main.rs"}),
                    output: Some(json!("contents")),
                    status: "done".into(),
                },
                Part::Diff { path: "src/lib.rs".into(), patch: "@@".into() },
                Part::File { path: "notes.txt".into(), mime: None },
            ],
        );

        let transfer = build(&store, &chat, "claude", None, "next", 0).unwrap();
        assert!(transfer.text.contains("[tool Read]"));
        assert!(transfer.text.contains("src/main.rs"));
        assert!(transfer.text.contains("-> \"contents\""));
        assert!(transfer.text.contains("[diff src/lib.rs]"));
        assert!(transfer.text.contains("[file notes.txt]"));
        assert!(transfer.text.contains("The person's new message:\nnext"));
        assert!(!transfer.truncated);
        assert_eq!(transfer.chars, transfer.text.chars().count());
    }

    #[test]
    fn honors_the_budget_and_keeps_the_first_and_newest_messages() {
        let (store, chat) = fixture();
        say(&store, &chat, "user", vec![Part::Text { text: "start".into() }]);
        for index in 0..20 {
            say(
                &store,
                &chat,
                "assistant",
                vec![Part::Text { text: format!("filler message number {index} with some words") }],
            );
        }
        say(&store, &chat, "user", vec![Part::Text { text: "newest question".into() }]);

        let transfer = build(&store, &chat, "claude", None, "answer", 200).unwrap();
        assert!(transfer.truncated);
        assert!(transfer.chars <= 200);
        assert!(transfer.text.contains("start"));
        assert!(transfer.text.contains("newest question"));
        assert!(!transfer.text.contains("filler message number 0"));
        assert!(transfer.text.contains("earlier messages omitted"));
        assert!(transfer.text.ends_with("The person's new message:\nanswer"));
    }

    #[test]
    fn build_at_truncates_after_the_named_turn() {
        let (store, chat) = fixture();
        let first = store.create_turn(&chat.id, "chat", Some("claude"), None).unwrap();
        store.add_message(&first.id, "user", &[Part::Text { text: "keep-me".into() }], "done").unwrap();
        let second = store.create_turn(&chat.id, "chat", Some("claude"), None).unwrap();
        store.add_message(&second.id, "assistant", &[Part::Text { text: "drop-me".into() }], "done").unwrap();

        let bounded = build_at(&store, &chat, "claude", None, "next", 0, Some(&first.id)).unwrap();
        assert!(bounded.text.contains("keep-me"));
        assert!(!bounded.text.contains("drop-me"));
        let whole = build_at(&store, &chat, "claude", None, "next", 0, None).unwrap();
        assert!(whole.text.contains("drop-me"));
    }

    #[test]
    fn never_duplicates_the_new_message() {
        let (store, chat) = fixture();
        say(&store, &chat, "user", vec![Part::Text { text: "first question".into() }]);
        say(&store, &chat, "assistant", vec![Part::Text { text: "first answer".into() }]);
        say(&store, &chat, "user", vec![Part::Text { text: "unique-new-token".into() }]);

        let transfer = build(&store, &chat, "claude", None, "unique-new-token", 0).unwrap();
        assert_eq!(transfer.text.matches("unique-new-token").count(), 1);
        assert!(transfer.text.ends_with("The person's new message:\nunique-new-token"));
    }
}
