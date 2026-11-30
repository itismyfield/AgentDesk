//! Completion-footer reconciler (#4049 S4-b1).
//!
//! The bridge and watcher notify this module about completion-footer state
//! changes; this module owns the registry transitions and the corresponding
//! Discord edits. Live in-progress footer edits remain on their existing paths
//! until S4-b2.

use std::sync::Arc;

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId};

use super::{ProviderKind, SharedData, single_message_panel as smp};
use crate::services::agent_protocol::StatusEvent;
use crate::services::discord::outbound::body_census::{BodyOffer, BodySource, forward};
use crate::services::legacy_body_census::request_context::current_census;
use crate::services::tui_o::channel_policy::ClaimReason;
use crate::services::tui_o::cutover::{BodyClaim, BodySend, BodySite, claim_then_send_at};

mod registry;

pub(in crate::services::discord) use registry::CompletionFooterOwner;

#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) use registry::{
    completion_footer_edit_for_registered_target_at,
    completion_footer_edit_for_registered_target_at_for_owner,
    completion_footer_edit_still_registered, completion_footer_forget_registered_target,
    completion_footer_record_edit_result, completion_footer_record_edit_result_for_edit,
    completion_footer_registered_failure_count,
    completion_footer_supersede_registered_target_for_owner, register_completion_footer_target,
    register_completion_footer_target_for_owner,
};

#[derive(Clone, Copy)]
pub(in crate::services::discord) enum FooterViewWriter<'a> {
    Bridge {
        shared: &'a SharedData,
    },
    Watcher {
        shared: &'a Arc<SharedData>,
        http: &'a Arc<serenity::Http>,
        /// Set for a watcher whose terminal edit is the channel's Legacy body.
        body: Option<BodyClaim<'a>>,
    },
    #[cfg(any(test, feature = "test-support"))]
    Test {
        shared: &'a SharedData,
        sink: &'a FooterViewTestSink,
    },
}

impl<'a> FooterViewWriter<'a> {
    pub(in crate::services::discord) fn bridge(shared: &'a SharedData) -> Self {
        Self::Bridge { shared }
    }

    pub(in crate::services::discord) fn watcher(
        shared: &'a Arc<SharedData>,
        http: &'a Arc<serenity::Http>,
    ) -> Self {
        Self::Watcher {
            shared,
            http,
            body: None,
        }
    }

    /// An edit carrying the assistant body claims `claim`'s channel just before it is sent.
    pub(in crate::services::discord) fn claiming(self, claim: BodyClaim<'a>) -> Self {
        match self {
            Self::Watcher { shared, http, .. } => Self::Watcher {
                shared,
                http,
                body: Some(claim),
            },
            other => other,
        }
    }

    async fn edit_body_message(
        self,
        channel_id: ChannelId,
        msg_id: MessageId,
        text: &str,
        carries_body: bool,
    ) -> Result<(), String> {
        let claim = match self {
            Self::Watcher { body, .. } => body.filter(|_| carries_body),
            _ => None,
        };
        BodySource::inherited()
            .observe(
                BodySite::FooterInitial,
                BodyOffer::body(carries_body),
                async {
                    let edit = || self.edit_channel_message(channel_id, msg_id, text, true);
                    BodySend::flatten(
                        claim_then_send_at(BodySite::FooterInitial, claim, edit).await,
                    )
                },
            )
            .await
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::services::discord) fn test(
        shared: &'a SharedData,
        sink: &'a FooterViewTestSink,
    ) -> Self {
        Self::Test { shared, sink }
    }

    fn shared(self) -> &'a SharedData {
        match self {
            Self::Bridge { shared } => shared,
            Self::Watcher { shared, .. } => shared.as_ref(),
            #[cfg(any(test, feature = "test-support"))]
            Self::Test { shared, .. } => shared,
        }
    }

    async fn wait_for_discord_lane(self, channel_id: ChannelId) {
        if let Self::Watcher { shared, .. } = self {
            super::rate_limit_wait(shared, channel_id).await;
        }
    }

    async fn edit_channel_message(
        self,
        channel_id: ChannelId,
        msg_id: MessageId,
        text: &str,
        wait_before_edit: bool,
    ) -> Result<(), String> {
        if wait_before_edit {
            self.wait_for_discord_lane(channel_id).await;
        }
        match self {
            Self::Bridge { shared } => {
                let Some(http) = shared.serenity_http_or_token_fallback() else {
                    return Err("no Discord HTTP available for completion footer edit".to_string());
                };
                forward(super::http::edit_channel_message(
                    &http, channel_id, msg_id, text,
                ))
                .await
                .map(|_| ())
                .map_err(|error| error.to_string())
            }
            Self::Watcher { http, .. } => forward(super::http::edit_channel_message(
                http, channel_id, msg_id, text,
            ))
            .await
            .map(|_| ())
            .map_err(|error| error.to_string()),
            #[cfg(any(test, feature = "test-support"))]
            Self::Test { sink, .. } => {
                sink.push(channel_id, msg_id, text);
                Ok(())
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::services::discord) struct FooterViewRecordedEdit {
    pub(in crate::services::discord) channel_id: ChannelId,
    pub(in crate::services::discord) message_id: MessageId,
    pub(in crate::services::discord) text: String,
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub(in crate::services::discord) struct FooterViewTestSink {
    edits: std::sync::Mutex<Vec<FooterViewRecordedEdit>>,
}

#[cfg(any(test, feature = "test-support"))]
impl FooterViewTestSink {
    fn push(&self, channel_id: ChannelId, message_id: MessageId, text: &str) {
        self.edits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(FooterViewRecordedEdit {
                channel_id,
                message_id,
                text: text.to_string(),
            });
    }

    pub(in crate::services::discord) fn edits(&self) -> Vec<FooterViewRecordedEdit> {
        self.edits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

#[derive(Debug, Clone)]
struct CompletionFooterTerminalEdit {
    message_id: MessageId,
    owner: CompletionFooterOwner,
    text: String,
    remove_after_edit: bool,
    completion_block: Option<String>,
    delivered_terminal_ids: Vec<super::placeholder_live_events::TerminalSlotId>,
    /// Whether the edit shows assistant text, not only footer chrome.
    carries_body: bool,
}

struct CompletedFooterPlan {
    supersede_edit: Option<registry::CompletionFooterEdit>,
    terminal_edit: Option<CompletionFooterTerminalEdit>,
}

#[allow(clippy::too_many_arguments)]
async fn prepare_turn_completed_footer(
    shared: &SharedData,
    channel_id: ChannelId,
    terminal_msg_id: Option<MessageId>,
    owner: CompletionFooterOwner,
    provider: &ProviderKind,
    terminal_text: &str,
    indicator: &str,
    background: bool,
    background_agent_pending: bool,
    wip_warning: Option<&super::turn_end_wip_warning::TurnEndWipWarningReservation>,
) -> CompletedFooterPlan {
    shared.ui.placeholder_live_events.push_status_event(
        channel_id,
        StatusEvent::TurnCompleted {
            background,
            background_agent_pending,
        },
    );
    let rendered = shared
        .ui
        .placeholder_live_events
        .render_completion_footer(channel_id, provider, indicator);
    let completion_block = super::turn_end_wip_warning::merge_turn_end_wip_warning(
        rendered.block.clone().unwrap_or_default(),
        wip_warning,
    );
    let merged_prefix =
        super::turn_end_wip_warning::split_merged_turn_end_wip_warning(&completion_block)
            .map(|(prefix, _)| smp::completion_footer_subtext(&prefix).len())
            .unwrap_or(usize::MAX);
    let inflight_started_at = super::inflight::load_inflight_state(provider, channel_id.get())
        .filter(|state| {
            if owner.user_msg_id != 0 {
                state.user_msg_id == owner.user_msg_id
            } else {
                terminal_msg_id.is_some_and(|message_id| state.current_msg_id == message_id.get())
                    && state.finalizer_turn_id != 0
            }
        })
        .map(|state| state.started_at);
    let metadata = super::completion_footer_metadata::load_completion_footer_metadata(
        shared,
        provider,
        owner.started_at_unix,
        inflight_started_at.as_deref(),
    )
    .await;
    let completion_block = super::completion_footer_metadata::append_completion_footer_metadata(
        completion_block,
        &metadata,
    );
    let completion_block = (!completion_block.trim().is_empty()).then_some(completion_block);
    let Some(msg_id) = terminal_msg_id else {
        return CompletedFooterPlan {
            supersede_edit: None,
            terminal_edit: None,
        };
    };
    let supersede_edit = registry::register_completion_footer_target_for_owner(
        channel_id,
        msg_id,
        owner,
        provider,
        chrono::Utc::now().timestamp(),
        terminal_text,
        completion_block.as_deref(),
        rendered.has_unfinished_entries,
    );
    let mut surviving_prefix = 0;
    let body = smp::completion_footer_base_body(terminal_text, provider);
    let text = smp::compose_completion_footer_text_tracked(
        &body,
        completion_block.as_deref(),
        &mut surviving_prefix,
    );
    let terminal_edit =
        (!text.trim().is_empty() && text != terminal_text).then(|| CompletionFooterTerminalEdit {
            message_id: msg_id,
            owner,
            text,
            remove_after_edit: !rendered.has_unfinished_entries,
            completion_block,
            delivered_terminal_ids: rendered
                .surviving_terminal_ids(surviving_prefix.min(merged_prefix)),
            carries_body: !body.trim().is_empty(),
        });
    CompletedFooterPlan {
        supersede_edit,
        terminal_edit,
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::services::discord) async fn note_turn_completed_footer(
    writer: FooterViewWriter<'_>,
    channel_id: ChannelId,
    terminal_msg_id: Option<MessageId>,
    owner: CompletionFooterOwner,
    provider: &ProviderKind,
    terminal_text: &str,
    indicator: &str,
    background: bool,
    background_agent_pending: bool,
    source: &'static str,
) -> bool {
    let inflight = super::turn_end_wip_warning::load_matching_inflight_state(
        provider,
        channel_id,
        Some(owner.user_msg_id),
    );
    let source_metadata = if current_census().is_some() {
        BodySource::captured(current_census())
    } else {
        inflight
            .as_ref()
            .map(BodySource::from_state)
            .unwrap_or_else(|| BodySource::captured(None))
    };
    let wip_warning = super::turn_end_wip_warning::reserve_turn_end_wip_warning(inflight.as_ref());
    let plan = source_metadata
        .clone()
        .scope(prepare_turn_completed_footer(
            writer.shared(),
            channel_id,
            terminal_msg_id,
            owner,
            provider,
            terminal_text,
            indicator,
            background,
            background_agent_pending,
            wip_warning.as_ref(),
        ))
        .await;
    if let Some(edit) = plan.supersede_edit
        && let Err(error) = BodySource::captured(edit.census.clone())
            .reason(ClaimReason::NoClaim)
            .observe(
                BodySite::FooterRefresh,
                BodyOffer::refresh(edit.carries_body, edit.legacy_body_confirmed),
                writer.edit_channel_message(channel_id, edit.message_id, &edit.text, true),
            )
            .await
    {
        tracing::warn!(
            "[footer_view_reconciler] failed to supersede completion footer message {} in channel {} from {}: {}",
            edit.message_id,
            channel_id,
            source,
            error
        );
    }
    let Some(terminal_edit) = plan.terminal_edit else {
        return true;
    };
    let edited = match source_metadata
        .scope(writer.edit_body_message(
            channel_id,
            terminal_edit.message_id,
            &terminal_edit.text,
            terminal_edit.carries_body,
        ))
        .await
    {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(
                "[footer_view_reconciler] failed to edit completion footer message {} in channel {} from {}: {}",
                terminal_edit.message_id,
                channel_id,
                source,
                error
            );
            false
        }
    };
    if edited && let Some(warning) = wip_warning {
        warning.commit();
    }
    let recorded = registry::completion_footer_record_committed_text_result_for_owner(
        channel_id,
        terminal_edit.message_id,
        terminal_edit.owner,
        terminal_edit.remove_after_edit,
        edited,
        &terminal_edit.text,
        terminal_edit.completion_block.as_deref(),
    );
    if edited && recorded {
        writer
            .shared()
            .ui
            .placeholder_live_events
            .evict_delivered_terminal_footer_tasks(
                channel_id,
                &terminal_edit.delivered_terminal_ids,
            );
    }
    edited
}

pub(in crate::services::discord) async fn note_footer_superseded(
    writer: FooterViewWriter<'_>,
    channel_id: ChannelId,
    owner: CompletionFooterOwner,
    source: &'static str,
) -> bool {
    let Some(edit) =
        registry::completion_footer_supersede_registered_target_for_owner(channel_id, Some(owner))
    else {
        return false;
    };
    match BodySource::captured(edit.census.clone())
        .reason(ClaimReason::NoClaim)
        .observe(
            BodySite::FooterRefresh,
            BodyOffer::refresh(edit.carries_body, edit.legacy_body_confirmed),
            writer.edit_channel_message(channel_id, edit.message_id, &edit.text, true),
        )
        .await
    {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(
                "[footer_view_reconciler] failed to supersede completion footer message {} in channel {} from {}: {}",
                edit.message_id,
                channel_id,
                source,
                error
            );
            false
        }
    }
}

pub(in crate::services::discord) async fn note_background_refresh_due(
    writer: FooterViewWriter<'_>,
    channel_id: ChannelId,
    owner: Option<CompletionFooterOwner>,
    indicator: &str,
    source: &'static str,
) -> bool {
    let edit = registry::completion_footer_edit_for_registered_target_at_for_owner(
        writer.shared(),
        channel_id,
        owner,
        indicator,
        chrono::Utc::now().timestamp(),
    );
    let Some(edit) = edit else {
        return false;
    };
    writer.wait_for_discord_lane(channel_id).await;
    if !registry::completion_footer_edit_still_registered(channel_id, &edit) {
        return false;
    }
    let edited = match BodySource::captured(edit.census.clone())
        .reason(ClaimReason::NoClaim)
        .observe(
            BodySite::FooterRefresh,
            BodyOffer::refresh(edit.carries_body, edit.legacy_body_confirmed),
            writer.edit_channel_message(channel_id, edit.message_id, &edit.text, false),
        )
        .await
    {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(
                "[footer_view_reconciler] failed to refresh completion footer message {} in channel {} from {}: {}",
                edit.message_id,
                channel_id,
                source,
                error
            );
            false
        }
    };
    registry::completion_footer_record_edit_result_for_edit(
        writer.shared(),
        channel_id,
        &edit,
        edited,
    );
    edited
}

pub(in crate::services::discord) async fn note_footer_suppressed_for_tui_mirror(
    writer: FooterViewWriter<'_>,
    channel_id: ChannelId,
    terminal_msg_id: Option<MessageId>,
    provider: &ProviderKind,
    terminal_text: &str,
    source: &'static str,
) -> bool {
    let Some(msg_id) = terminal_msg_id else {
        return true;
    };
    registry::completion_footer_forget_registered_target_if_message(channel_id, msg_id);
    let Some(finalized) =
        smp::finalize_streaming_footer_with_completion(terminal_text, provider, None)
    else {
        return true;
    };
    match BodySource::captured(current_census())
        .observe(
            BodySite::FooterStrip,
            BodyOffer::body(!finalized.trim().is_empty()),
            writer.edit_body_message(channel_id, msg_id, &finalized, !finalized.trim().is_empty()),
        )
        .await
    {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(
                "[footer_view_reconciler] failed to strip TUI mirror completion footer on message {} in channel {} from {}: {}",
                msg_id,
                channel_id,
                source,
                error
            );
            false
        }
    }
}

pub(in crate::services::discord) fn note_footer_suppressed_for_message_takeover(
    channel_id: ChannelId,
    message_id: MessageId,
) -> bool {
    registry::completion_footer_forget_registered_target_if_message(channel_id, message_id)
}

pub(in crate::services::discord) fn completion_footer_has_registered_target(
    channel_id: ChannelId,
) -> bool {
    registry::completion_footer_has_registered_target(channel_id)
}

#[cfg(test)]
pub(in crate::services::discord) fn register_completion_footer_target_for_test(
    channel_id: ChannelId,
    message_id: MessageId,
    provider: &ProviderKind,
) {
    let _ = registry::register_completion_footer_target(
        channel_id,
        message_id,
        provider,
        chrono::Utc::now().timestamp(),
        "test footer",
        Some("test completion block"),
        true,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_unfinished_subagent(channel_id: ChannelId) -> Arc<SharedData> {
        let shared = super::super::make_shared_data_for_tests();
        shared.ui.placeholder_live_events.push_status_event(
            channel_id,
            StatusEvent::SubagentStart {
                subagent_type: Some("bgworker".to_string()),
                desc: Some("Review".to_string()),
                agent_id: None,
                tool_use_id: Some(format!("toolu_agent_{}", channel_id.get())),
                background: true,
            },
        );
        shared
    }

    #[tokio::test]
    async fn final_wire_completion_and_refresh_evict_only_after_success_5304() {
        let channel = ChannelId::new(5_304_101);
        let shared = super::super::make_shared_data_for_tests();
        let events = &shared.ui.placeholder_live_events;
        let finish = |id: &str, summary: &str| {
            events.push_status_event(
                channel,
                StatusEvent::BackgroundTaskStart {
                    name: "Bash".into(),
                    summary: summary.into(),
                    tool_use_id: id.into(),
                },
            );
            events.push_status_event(
                channel,
                StatusEvent::BackgroundTaskEnd {
                    tool_use_id: id.into(),
                    success: true,
                },
            );
        };
        finish("5304-done", "정산 작업");
        events.push_status_event(
            channel,
            StatusEvent::BackgroundTaskStart {
                name: "Bash".into(),
                summary: "running".into(),
                tool_use_id: "5304-running".into(),
            },
        );
        let ids = || {
            events
                .render_completion_footer(channel, &ProviderKind::Claude, "x")
                .delivered_terminal_ids
        };
        let original = ids();
        assert_eq!(original.len(), 1);
        let sink = FooterViewTestSink::default();
        let owner = CompletionFooterOwner::new(5_304_102, chrono::Utc::now().timestamp());
        let complete = |text, indicator| {
            note_turn_completed_footer(
                FooterViewWriter::test(&shared, &sink),
                channel,
                Some(MessageId::new(5_304_103)),
                owner,
                &ProviderKind::Claude,
                text,
                indicator,
                false,
                false,
                "5304",
            )
        };
        assert!(complete("본문 가짜 ✓ ✗", "```").await);
        assert_eq!(sink.edits().len(), 1);
        assert!(!sink.edits()[0].text.contains("정산 작업 ✓"));
        assert_eq!(ids(), original);
        // Same slot was not credited by completion; a later refresh fits.
        let edit = registry::completion_footer_edit_for_registered_target_at(
            &shared,
            channel,
            "y",
            owner.started_at_unix + 1,
        )
        .unwrap();
        assert_eq!(edit.delivered_terminal_ids, original);
        registry::completion_footer_record_edit_result_for_edit(&shared, channel, &edit, false);
        assert_eq!(ids(), original);
        assert!(
            note_background_refresh_due(
                FooterViewWriter::test(&shared, &sink),
                channel,
                Some(owner),
                "y",
                "5304"
            )
            .await
        );
        assert_eq!(sink.edits().len(), 2);
        assert!(sink.edits()[1].text.contains("정산 작업 ✓"));
        assert!(ids().is_empty());
        finish("5304-normal", "normal");
        assert!(complete("본문", "z").await);
        assert!(sink.edits().last().unwrap().text.contains("normal ✓"));
        assert!(ids().is_empty());
        completion_footer_forget_registered_target(channel);
    }

    #[tokio::test]
    async fn bridge_watcher_completion_notifications_render_identical_edits() {
        let provider = ProviderKind::Claude;
        let bridge_channel = ChannelId::new(4_049_401);
        let watcher_channel = ChannelId::new(4_049_402);
        let bridge_shared = push_unfinished_subagent(bridge_channel);
        let watcher_shared = push_unfinished_subagent(watcher_channel);
        let bridge_sink = FooterViewTestSink::default();
        let watcher_sink = FooterViewTestSink::default();

        assert!(
            note_turn_completed_footer(
                FooterViewWriter::test(bridge_shared.as_ref(), &bridge_sink),
                bridge_channel,
                Some(MessageId::new(4_049_501)),
                CompletionFooterOwner::new(4_049_601, 1_800_000_000),
                &provider,
                "Final answer",
                "⠸",
                false,
                false,
                "bridge_test",
            )
            .await
        );
        assert!(
            note_turn_completed_footer(
                FooterViewWriter::test(watcher_shared.as_ref(), &watcher_sink),
                watcher_channel,
                Some(MessageId::new(4_049_502)),
                CompletionFooterOwner::new(4_049_602, 1_800_000_000),
                &provider,
                "Final answer",
                "⠸",
                false,
                false,
                "watcher_test",
            )
            .await
        );

        let bridge_edits = bridge_sink.edits();
        let watcher_edits = watcher_sink.edits();
        assert_eq!(bridge_edits.len(), 1);
        assert_eq!(watcher_edits.len(), 1);
        assert_eq!(bridge_edits[0].text, watcher_edits[0].text);
        completion_footer_forget_registered_target(bridge_channel);
        completion_footer_forget_registered_target(watcher_channel);
    }

    #[tokio::test]
    async fn footer_supersede_is_idempotent() {
        let channel_id = ChannelId::new(4_049_411);
        let shared = push_unfinished_subagent(channel_id);
        let sink = FooterViewTestSink::default();
        let provider = ProviderKind::Codex;
        let owner = CompletionFooterOwner::new(4_049_611, 1_800_000_000);
        let _ = register_completion_footer_target_for_owner(
            channel_id,
            MessageId::new(4_049_511),
            owner,
            &provider,
            owner.started_at_unix,
            "Old answer",
            None,
            true,
        );

        assert!(
            note_footer_superseded(
                FooterViewWriter::test(shared.as_ref(), &sink),
                channel_id,
                owner,
                "supersede_test",
            )
            .await
        );
        assert!(
            !note_footer_superseded(
                FooterViewWriter::test(shared.as_ref(), &sink),
                channel_id,
                owner,
                "supersede_test",
            )
            .await
        );
        assert_eq!(sink.edits().len(), 1);
    }

    #[tokio::test]
    async fn unfinished_background_refresh_schedules_registered_footer_edit() {
        use crate::services::discord::outbound::raw_output::tests as recording;
        if recording::isolated(
            concat!(
                module_path!(),
                "::unfinished_background_refresh_schedules_registered_footer_edit"
            )
            .trim_start_matches(concat!(env!("CARGO_CRATE_NAME"), "::")),
        ) {
            return;
        }
        let channel_id = ChannelId::new(4_049_421);
        let shared = push_unfinished_subagent(channel_id);
        let sink = FooterViewTestSink::default();
        let provider = ProviderKind::Claude;
        let owner = CompletionFooterOwner::new(4_049_621, 1_800_000_000);
        let _ = register_completion_footer_target_for_owner(
            channel_id,
            MessageId::new(4_049_521),
            owner,
            &provider,
            owner.started_at_unix,
            "Final answer",
            None,
            true,
        );

        assert!(
            note_background_refresh_due(
                FooterViewWriter::test(shared.as_ref(), &sink),
                channel_id,
                Some(owner),
                "⠼",
                "refresh_test",
            )
            .await
        );
        let edits = sink.edits();
        assert_eq!(edits.len(), 1);
        assert!(edits[0].text.contains("Review ⠼"));
        assert!(completion_footer_has_registered_target(channel_id));
        completion_footer_forget_registered_target(channel_id);
        let log = recording::journal().await;
        let mock =
            recording::Mock::start((0..48).map(|_| recording::message(4_049_999)).collect()).await;
        let http = Arc::new(recording::client(&mock));
        for (case, body, known, registered_only, original_o, legacy_created) in [
            (4_049_451, "Final answer", true, false, false, true),
            (4_049_452, "", true, false, false, true),
            (4_049_453, "Final answer", false, false, false, false),
            (4_049_454, "Old answer", false, true, false, false),
            (4_049_455, "O answer", false, false, true, false),
            (4_049_456, "Unproven author", true, false, false, false),
            (4_049_457, "Nonce echo", true, false, false, false),
        ] {
            let channel = ChannelId::new(case);
            let shared = push_unfinished_subagent(channel);
            let owner = CompletionFooterOwner::new(case + 100, chrono::Utc::now().timestamp());
            let message = MessageId::new(case + 200);
            let mut state = super::super::inflight::InflightTurnState::new(
                provider.clone(),
                case,
                None,
                1,
                owner.user_msg_id,
                message.get(),
                "input".into(),
                None,
                None,
                None,
                None,
                0,
            );
            state.runtime_kind =
                Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
            let source = if original_o {
                BodySource::captured(Some(
                    serde_json::json!({"binding_mode":"TUI","body_owner":"O","output_class":"OBody"}),
                ))
            } else if known {
                BodySource::from_state(&state)
            } else {
                BodySource::captured(None)
            };
            let message = if registered_only {
                message
            } else if case == 4_049_457 {
                source
                    .clone()
                    .observe(
                        BodySite::WatcherStreaming,
                        BodyOffer::NonBody,
                        super::super::http::send_channel_message_with_nonce(
                            &http,
                            channel,
                            "placeholder",
                            "existing-nonce",
                        ),
                    )
                    .await
                    .unwrap()
                    .id
            } else {
                let create =
                    super::super::http::send_channel_message(&http, channel, "placeholder");
                let created = if legacy_created {
                    source
                        .clone()
                        .observe(BodySite::WatcherStreaming, BodyOffer::NonBody, create)
                        .await
                } else {
                    crate::services::legacy_body_census::request_context::census_scope(None, create)
                        .await
                };
                created.unwrap().id
            };
            let writer = FooterViewWriter::watcher(&shared, &http);
            if registered_only {
                register_completion_footer_target_for_owner(
                    channel,
                    message,
                    owner,
                    &provider,
                    owner.started_at_unix,
                    body,
                    None,
                    true,
                );
            } else {
                let lock = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(log.parent().unwrap().join("writer.lock"))
                    .unwrap();
                lock.lock().unwrap();
                let before = mock.requests().len();
                let outcome = tokio::time::timeout(
                    std::time::Duration::from_secs(3),
                    source.clone().scope(note_turn_completed_footer(
                        writer,
                        channel,
                        Some(message),
                        owner,
                        &provider,
                        body,
                        "⠋",
                        false,
                        true,
                        "recording",
                    )),
                )
                .await;
                let wire = mock.requests().len() - before;
                drop(lock);
                assert!(
                    matches!(outcome, Ok(true)) && wire == 1,
                    "initial footer must send while journal is blocked: {case}"
                );
            }
            // A later trigger belongs to a different source; refresh retains the registered origin.
            for indicator in ["⠼", "⠇"] {
                assert!(crate::services::legacy_body_census::request_context::census_scope(Some(serde_json::json!({"site":"unrelated-trigger", "binding_mode":"NON_TUI", "body_owner":"O"})),
                    note_background_refresh_due(writer, channel, Some(owner), indicator, "recording")).await);
            }
            assert!(note_footer_superseded(writer, channel, owner, "recording").await);
            if !body.is_empty() {
                let dirty = format!(
                    "{body}\n\n{}",
                    smp::compose_footer_status_block("⠸", "🟢 진행 중 — Claude (<t:1700000000:R>)")
                );
                assert!(
                    source
                        .scope(note_footer_suppressed_for_tui_mirror(
                            writer,
                            channel,
                            Some(message),
                            &provider,
                            &dirty,
                            "recording"
                        ))
                        .await
                );
            }
            recording::flushed().await;
            let rows: Vec<serde_json::Value> = std::fs::read_to_string(&log)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .filter(|row| row["kind"] == "target" && row["channel"] == case)
                .collect();
            if body.is_empty() {
                assert!(rows.is_empty(), "pure footer panels are N");
                continue;
            }
            let expected = if registered_only { 8 } else { 10 };
            assert_eq!(
                rows.len(),
                expected,
                "initial/refresh/supersede/strip each own one begin/result: {case}"
            );
            let refresh: Vec<_> = rows
                .iter()
                .filter(|row| row["census"]["site"] == "FOOTER-REFRESH")
                .collect();
            assert_eq!(refresh.len(), 6);
            assert!(refresh.iter().all(|row| row["census"]["output_class"]
                == if known && legacy_created {
                    "LegacyBodyRefresh"
                } else {
                    "UnknownBody"
                }));
            if known {
                assert!(
                    rows.iter()
                        .all(|row| row["census"]["binding_mode"] == "TUI")
                );
                assert_eq!(
                    rows.iter()
                        .filter(|row| row["census"]["site"] == "FOOTER-INITIAL"
                            && row["census"]["output_class"] == "LegacyBody")
                        .count(),
                    2
                );
                assert_eq!(
                    rows.iter()
                        .filter(|row| row["census"]["site"] == "FOOTER-STRIP"
                            && row["census"]["output_class"] == "LegacyBody")
                        .count(),
                    2
                );
            } else {
                assert!(
                    rows.iter()
                        .all(|row| row["census"]["output_class"] == "UnknownBody")
                );
            }
        }
    }

    #[tokio::test]
    async fn tui_suppress_for_clean_mirror_forgets_target_without_write() {
        let channel_id = ChannelId::new(4_049_431);
        let shared = push_unfinished_subagent(channel_id);
        let sink = FooterViewTestSink::default();
        let provider = ProviderKind::Claude;
        let owner = CompletionFooterOwner::new(4_049_631, 1_800_000_000);
        let msg_id = MessageId::new(4_049_531);
        let _ = register_completion_footer_target_for_owner(
            channel_id,
            msg_id,
            owner,
            &provider,
            owner.started_at_unix,
            "Final answer",
            None,
            true,
        );

        assert!(
            note_footer_suppressed_for_tui_mirror(
                FooterViewWriter::test(shared.as_ref(), &sink),
                channel_id,
                Some(msg_id),
                &provider,
                "Final answer",
                "tui_suppress_test",
            )
            .await
        );
        assert!(sink.edits().is_empty());
        assert!(!completion_footer_has_registered_target(channel_id));
    }

    #[test]
    fn generation_guard_rejects_stale_two_message_status_completion() {
        assert!(super::super::turn_bridge::two_message_status_edit_generation_is_stale(1, true, 2));
        assert!(
            !super::super::turn_bridge::two_message_status_edit_generation_is_stale(1, false, 2)
        );
        assert!(
            !super::super::turn_bridge::two_message_status_edit_generation_is_stale(2, true, 2)
        );
    }
}
