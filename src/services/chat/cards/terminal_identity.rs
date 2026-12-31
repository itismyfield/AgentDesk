use crate::domain::ids::ChannelId;

use super::super::tui_task_card as card;
use super::*;
use crate::services::tui_o::store::OStore;

pub(in crate::services::chat) fn footer_background_marker_session_key(
    channel_id: ChannelId,
    event_key: &str,
) -> String {
    format!("footer_background:ch:{}:{event_key}", channel_id.get())
}

impl TaskCardEvent {
    pub(crate) fn from_subagent_answer(
        channel_id: u64,
        provider: &str,
        session_key: &str,
        id: String,
        answer: String,
    ) -> Self {
        let key = semantic_event_key(Some(&id), None, "");
        Self {
            scope: TaskCardScope::new(channel_id, provider, session_key, key, Some(&id)),
            task_id: Some(id),
            tool_use_id: None,
            payload: TaskCardPayload::Subagent(format!("✅ 하위 에이전트 완료\n{answer}")),
        }
    }

    pub fn named(&self) -> Self {
        let mut event = self.clone();
        let TaskCardPayload::Task(note) = &mut event.payload else {
            return event;
        };
        let summary = card::decode_entities_once(note.summary.as_deref().unwrap_or(""));
        let ("background", Some((kind, quoted))) = (note.kind(), summary.split_once('"')) else {
            return event;
        };
        let (command, ending) = quoted.rsplit_once('"').unwrap_or(("", ""));
        let stored = crate::config::runtime_root()
            .and_then(|root| OStore::existing(&root))
            .zip(self.tool_use_id.as_deref())
            .and_then(|(store, call)| store.command_name(self.scope.channel_id, call));
        let name = stored
            .or_else(|| crate::domain::tool_summary::program_name(command))
            .unwrap_or_else(|| card::BACKGROUND_COMMAND_LABEL.into());
        note.summary = Some(format!("{kind}\"{name}\"{ending}").replace('&', "&amp;"));
        event
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn from_task_prompt(
        channel_id: u64,
        provider: &str,
        session_key: &str,
        raw_prompt: &str,
    ) -> Self {
        Self::from_task_prompt_with_source_event_id(
            channel_id,
            provider,
            session_key,
            raw_prompt,
            None,
        )
    }

    pub fn from_task_prompt_with_source_event_id(
        channel_id: u64,
        provider: &str,
        session_key: &str,
        raw_prompt: &str,
        source_event_id: Option<&str>,
    ) -> Self {
        let note = card::parse_task_notification(raw_prompt);
        let task_id = clean_optional(note.task_id.as_deref());
        let tool_use_id = clean_optional(note.tool_use_id.as_deref());
        let normalized_payload = normalized_task_payload_fingerprint(
            task_id.as_deref(),
            tool_use_id.as_deref(),
            note.status.as_deref().unwrap_or(""),
            note.summary.as_deref().unwrap_or(""),
        );
        let event_key = semantic_event_key(
            task_id.as_deref(),
            tool_use_id.as_deref(),
            &normalized_payload,
        );
        Self {
            scope: TaskCardScope::new(
                channel_id,
                provider,
                session_key,
                event_key,
                source_event_id,
            ),
            task_id,
            tool_use_id,
            payload: TaskCardPayload::Task(note),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn from_subagent_prompt(
        channel_id: u64,
        provider: &str,
        session_key: &str,
        raw_prompt: &str,
    ) -> Self {
        Self::from_subagent_prompt_with_source_event_id(
            channel_id,
            provider,
            session_key,
            raw_prompt,
            None,
        )
    }

    pub fn from_subagent_prompt_with_source_event_id(
        channel_id: u64,
        provider: &str,
        session_key: &str,
        raw_prompt: &str,
        source_event_id: Option<&str>,
    ) -> Self {
        let semantic = super::super::response_sanitizer::subagent_notification_card::semantic_event(
            raw_prompt,
        )
        .unwrap_or_else(|| {
            super::super::response_sanitizer::subagent_notification_card::SubagentNotificationSemantic {
                task_id: None,
                tool_use_id: None,
                payload_fingerprint: fingerprint(&[
                    "malformed-subagent",
                    &card::strip_terminal_controls(raw_prompt),
                ]),
            }
        });
        let event_key = semantic_event_key(
            semantic.task_id.as_deref(),
            semantic.tool_use_id.as_deref(),
            &semantic.payload_fingerprint,
        );
        Self {
            scope: TaskCardScope::new(
                channel_id,
                provider,
                session_key,
                event_key,
                source_event_id,
            ),
            task_id: semantic.task_id,
            tool_use_id: semantic.tool_use_id,
            payload: TaskCardPayload::Subagent(
                super::super::response_sanitizer::subagent_notification_card::format_subagent_notification_card(
                    Some(session_key),
                    raw_prompt,
                ),
            ),
        }
    }
}

impl TaskCardScope {
    fn new(
        channel_id: u64,
        provider: &str,
        session_key: &str,
        event_key: String,
        source_event_id: Option<&str>,
    ) -> Self {
        let provider = provider.trim().to_ascii_lowercase();
        let terminal_delivery_fingerprint = source_event_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(|id| full_fingerprint(&["task-terminal-source-v1", &provider, id]));
        Self {
            channel_id,
            provider,
            session_key: session_key.to_owned(),
            event_key,
            terminal_delivery_fingerprint,
        }
    }
}
