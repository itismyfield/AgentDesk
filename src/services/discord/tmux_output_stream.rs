use super::*;

pub fn flush_placeholder_live_events(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    tool_state: &mut WatcherToolState,
) -> bool {
    let events = tool_state.take_placeholder_events();
    let status_events = tool_state.take_status_events();
    let mut dirty = false;
    if !events.is_empty() {
        shared
            .ui
            .placeholder_live_events
            .push_many(channel_id, events);
        dirty = true;
    }
    if !status_events.is_empty() {
        shared
            .ui
            .placeholder_live_events
            .push_status_events(channel_id, status_events);
        dirty = true;
    }
    dirty
}

pub fn force_next_watcher_status_update(last_status_update: &mut tokio::time::Instant) {
    *last_status_update =
        tokio::time::Instant::now() - crate::services::discord::status_update_interval();
}

pub fn build_watcher_placeholder_status_block(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    indicator: &str,
    prev_tool_status: Option<&str>,
    current_tool_line: Option<&str>,
    full_response: &str,
    status_panel_msg_id: Option<serenity::MessageId>,
) -> String {
    if status_panel_msg_id.is_some() {
        return crate::services::discord::formatting::build_processing_status_block(indicator);
    }
    let status_block = crate::services::discord::formatting::build_placeholder_status_block(
        indicator,
        prev_tool_status,
        current_tool_line,
        full_response,
    );
    if let Some(block) = shared.ui.placeholder_live_events.render_block(channel_id) {
        return format!("{status_block}\n{block}");
    }
    status_block
}

#[path = "tmux_output_stream/native_codex.rs"]
mod native_codex;
pub use crate::services::discord::turn_finalizer::transcript_lines::{
    WatcherToolState, process_watcher_lines, process_watcher_lines_for_turn,
};
pub use native_codex::{is_native_codex_payload, read_native_codex_state, watcher_source_witness};

#[cfg(any(test, feature = "test-support"))]
pub use native_codex::{codex_native_read_for_tests, codex_source_witness_present_for_tests};

#[cfg(test)]
#[path = "tmux_output_stream/tests/section_replay_tests.rs"]
mod section_replay_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watcher_placeholder_inlines_recent_events_only_without_a_status_panel() {
        let shared = crate::services::discord::make_shared_data_for_tests();
        let channel_id = ChannelId::new(7_650_301);
        shared.ui.placeholder_live_events.push_event(
            channel_id,
            crate::services::discord::placeholder_live_events::RecentPlaceholderEvent::tool_use(
                "Bash",
                r#"{"command":"echo watcher"}"#,
            )
            .unwrap(),
        );
        let inline =
            build_watcher_placeholder_status_block(&shared, channel_id, "⠋", None, None, "", None);
        assert!(inline.contains("[Bash]"), "{inline}");
        let bound = build_watcher_placeholder_status_block(
            &shared,
            channel_id,
            "⠋",
            None,
            None,
            "",
            Some(MessageId::new(99)),
        );
        assert_eq!(
            bound,
            crate::services::discord::formatting::build_processing_status_block("⠋")
        );
    }
}
