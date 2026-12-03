use super::*;
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Request {
    Post(String, String),
    Edit(u64, String),
}

#[derive(Default)]
struct Transport {
    calls: Mutex<Vec<Request>>,
    messages: Mutex<std::collections::BTreeMap<String, (u64, String)>>,
    next: AtomicU64,
}

impl TaskCardTransport for Transport {
    async fn post_card(
        &self,
        _: &CardBot,
        _: u64,
        content: &str,
        nonce: &str,
    ) -> Result<u64, TaskCardTransportError> {
        self.calls
            .lock()
            .unwrap()
            .push(Request::Post(nonce.into(), content.into()));
        let mut messages = self.messages.lock().unwrap();
        if let Some((id, original)) = messages.get(nonce) {
            assert_eq!(
                content, original,
                "pending nonce must retain the exact original POST bytes"
            );
            return Ok(*id);
        }
        let id = self.next.fetch_add(1, Ordering::SeqCst) + 581_900;
        messages.insert(nonce.into(), (id, content.into()));
        Ok(id)
    }

    async fn edit_card(
        &self,
        _: &CardBot,
        _: u64,
        id: u64,
        content: &str,
    ) -> Result<(), TaskCardTransportError> {
        self.calls
            .lock()
            .unwrap()
            .push(Request::Edit(id, content.into()));
        let mut messages = self.messages.lock().unwrap();
        let (_, text) = messages
            .values_mut()
            .find(|(message_id, _)| *message_id == id)
            .unwrap();
        *text = content.into();
        Ok(())
    }
}

fn event(channel: u64) -> TaskCardEvent {
    TaskCardEvent::from_task_prompt_with_source_event_id(
        channel,
        "claude",
        "metadata-replay-fixture",
        &format!(
            "<task-notification><task-id>retire-{channel}</task-id><status>completed</status><summary>Task complete</summary><result>Original result retained.</result></task-notification>"
        ),
        Some(&format!("metadata-source-{channel}")),
    )
}

fn clients() -> CardDeliveryClients {
    CardDeliveryClients::new([CardBot::new(
        "notify",
        std::sync::Arc::new(crate::services::discord::serenity::Http::new("test-token")),
    )])
}

fn metadata() -> crate::services::discord::completion_footer_metadata::CompletionFooterMetadata {
    crate::services::discord::completion_footer_metadata::completion_footer_metadata_from_block(
        Some(
            "\n\u{2063}\n⏱ 2m 34s\n📦 265.0k / 1.0M (26%) · auto-compact 80%\n⏳ 5h: 3% (4h39m)\n🖥️ node-a",
        ),
    )
}

#[path = "metadata_retirement_pg_tests.rs"]
mod pg;
