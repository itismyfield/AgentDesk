use poise::serenity_prelude::ChannelId;

use super::*;
use crate::services::tui_o::store::OStore;
use crate::services::tui_o::writer::host::process_readiness;

const CALL_RECORD_LIMIT: std::time::Duration = std::time::Duration::from_secs(3);

pub(in crate::services::discord) fn footer_background_marker_session_key(
    channel_id: ChannelId,
    event_key: &str,
) -> String {
    format!("footer_background:ch:{}:{event_key}", channel_id.get())
}

impl TaskCardEvent {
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

    pub async fn observe_task_prompt(
        channel_id: u64,
        provider: &str,
        session_key: &str,
        raw_prompt: &str,
        source_event_id: Option<&str>,
    ) -> Self {
        let note = super::super::tui_task_card::parse_task_notification(raw_prompt);
        if let ("background", Some(call)) = (note.kind(), note.tool_use_id.and_then(clean_owned)) {
            process_readiness()
                .undelivered_when(channel_id, CALL_RECORD_LIMIT, |owed| {
                    owed.uncaptured == 0 && !owed.open_calls.contains(&call)
                })
                .await;
        }
        Self::from_task_prompt_with_source_event_id(
            channel_id,
            provider,
            session_key,
            raw_prompt,
            source_event_id,
        )
    }

    pub fn from_task_prompt_with_source_event_id(
        channel_id: u64,
        provider: &str,
        session_key: &str,
        raw_prompt: &str,
        source_event_id: Option<&str>,
    ) -> Self {
        let mut note = super::super::tui_task_card::parse_task_notification(raw_prompt);
        let task_id = note.task_id.clone().and_then(clean_owned);
        let tool_use_id = note.tool_use_id.clone().and_then(clean_owned);
        let normalized_payload = normalized_task_payload_fingerprint(
            task_id.as_deref(),
            tool_use_id.as_deref(),
            note.status.as_deref().unwrap_or(""),
            note.summary.as_deref().unwrap_or(""),
        );
        super::super::tui_task_card::name_command(&mut note, |raw| {
            let store = OStore::existing(&crate::config::runtime_root()?)?;
            store.command_name(channel_id, tool_use_id.as_deref()?, raw)
        });
        let terminal_delivery_fingerprint = source_event_id
            .map(str::trim)
            .filter(|source_event_id| !source_event_id.is_empty())
            .map(|source_event_id| terminal_source_fingerprint(provider, source_event_id));
        let event_key = semantic_event_key(
            task_id.as_deref(),
            tool_use_id.as_deref(),
            &normalized_payload,
        );
        Self {
            scope: source_bound_scope(
                channel_id,
                provider,
                session_key,
                event_key,
                terminal_delivery_fingerprint,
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
                    &super::super::tui_task_card::strip_terminal_controls(raw_prompt),
                ]),
            }
        });
        let terminal_delivery_fingerprint = source_event_id
            .map(str::trim)
            .filter(|source_event_id| !source_event_id.is_empty())
            .map(|source_event_id| terminal_source_fingerprint(provider, source_event_id));
        let event_key = semantic_event_key(
            semantic.task_id.as_deref(),
            semantic.tool_use_id.as_deref(),
            &semantic.payload_fingerprint,
        );
        Self {
            scope: source_bound_scope(
                channel_id,
                provider,
                session_key,
                event_key,
                terminal_delivery_fingerprint,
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

fn source_bound_scope(
    channel_id: u64,
    provider: &str,
    session_key: &str,
    event_key: String,
    terminal_delivery_fingerprint: Option<String>,
) -> TaskCardScope {
    match terminal_delivery_fingerprint {
        Some(fingerprint) => TaskCardScope::new(channel_id, provider, session_key, event_key)
            .with_terminal_delivery_fingerprint(fingerprint),
        None => TaskCardScope::new(channel_id, provider, session_key, event_key),
    }
}

fn terminal_source_fingerprint(provider: &str, source_event_id: &str) -> String {
    full_fingerprint(&[
        "task-terminal-source-v1",
        &provider.trim().to_ascii_lowercase(),
        source_event_id,
    ])
}
