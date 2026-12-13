//! Claude/Codex restart handoff marker: the dead turn's message becomes the marker
//! alone, at most once, and never carries the turn's partial body.

use std::sync::Arc;

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId};

use super::*;
use crate::services::discord::SharedData;

/// Rewrites `message_id` to `marker` (reposting only on a 4xx rejection) and reports whether
/// the dead turn's row may be cleared; leftover continuation chunks are deleted first.
pub(in crate::services::discord) async fn replace_with_restart_marker(
    http: &serenity::Http,
    channel_id: ChannelId,
    message_id: MessageId,
    marker: &str,
    shared: &Arc<SharedData>,
) -> bool {
    if !reclaim_continuations(http, channel_id, message_id, shared).await {
        tracing::warn!(
            channel_id = channel_id.get(),
            message = message_id.get(),
            "restart marker waits for leftover continuation cleanup"
        );
        return false;
    }
    rate_limit_wait(shared, channel_id).await;
    let error = match crate::services::discord::http::edit_channel_message(
        http, channel_id, message_id, marker,
    )
    .await
    {
        Ok(_) => return true,
        Err(error) => error,
    };
    if !edit_definitely_rejected(&error) {
        tracing::warn!(channel_id = channel_id.get(), message = message_id.get(), %error, "restart marker edit outcome unknown; not resending");
        return true;
    }
    rate_limit_wait(shared, channel_id).await;
    match crate::services::discord::http::send_channel_message(http, channel_id, marker).await {
        Ok(_) => true,
        Err(error) => {
            tracing::warn!(channel_id = channel_id.get(), %error, "restart marker repost after rejected edit failed");
            false
        }
    }
}

/// Discord answered 4xx (Unknown Message, another author's message, ...), so the edit never landed.
fn edit_definitely_rejected(error: &serenity::Error) -> bool {
    matches!(error, serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response))
        if response.status_code.is_client_error())
}

/// The rollback settlement `replace_long_message_raw_deferred` runs before its edit.
async fn reclaim_continuations(
    http: &serenity::Http,
    channel_id: ChannelId,
    message_id: MessageId,
    shared: &Arc<SharedData>,
) -> bool {
    let key = replace_continuation_rollback_key(channel_id, message_id);
    let pending = match claim_replace_continuation_rollback(&key) {
        ReplaceContinuationRollbackClaim::None => return true,
        ReplaceContinuationRollbackClaim::InProgress(_) => return false,
        ReplaceContinuationRollbackClaim::Owner(pending) => pending,
    };
    let cleanup =
        cleanup_replace_continuations_after_failure(http, channel_id, &pending, shared).await;
    if cleanup.failed_message_ids.is_empty() {
        if clear_replace_continuation_rollback(&key).is_ok() {
            return true;
        }
        unclaim_replace_continuation_rollback(&key);
        return false;
    }
    if record_replace_continuation_rollback(&key, cleanup.failed_message_ids.clone()).is_err() {
        record_replace_continuation_rollback_memory_only(&key, cleanup.failed_message_ids);
    }
    false
}

#[cfg(test)]
mod tests {
    use crate::services::discord::recovery_engine::o_cut_recorder::start_rejecting_foreign_edits;
    use poise::serenity_prelude::{ChannelId, MessageId};

    /// A 404-rejected Codex handoff edit reposts the marker once after reclaiming continuations,
    /// never showing the saved partial.
    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn rejected_restart_marker_edit_reposts_once_after_reclaiming_continuations() {
        use crate::services::agent_protocol::RuntimeHandoffKind;
        use crate::services::discord::inflight::{self, InflightTurnState};
        use crate::services::discord::recovery_engine::o_cut_recorder::start_rejecting_edits;
        use crate::services::discord::turn_finalizer::tests::with_isolated_runtime_root;
        use crate::services::provider::ProviderKind;
        const CHANNEL: u64 = 9_425_071;
        const MESSAGE: u64 = 9_425_911;
        let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
        with_isolated_runtime_root(|| async move {
            let shared = crate::services::discord::make_shared_data_for_tests();
            let recorder = start_rejecting_edits(CHANNEL).await;
            let key = super::replace_continuation_rollback_key(
                ChannelId::new(CHANNEL),
                MessageId::new(MESSAGE),
            );
            super::record_replace_continuation_rollback(&key, vec![9_425_801, 9_425_802]).unwrap();
            let mut state = InflightTurnState::new(
                ProviderKind::Codex,
                CHANNEL,
                None,
                1,
                10,
                MESSAGE,
                "restart me".to_string(),
                None,
                Some(format!("AgentDesk-codex-o-cut-{CHANNEL}")),
                None,
                None,
                0,
            );
            state.runtime_kind = Some(RuntimeHandoffKind::CodexTui);
            state.full_response = "saved older partial".to_string();
            inflight::save_inflight_state(&state).unwrap();
            let state = inflight::load_inflight_state(&ProviderKind::Codex, CHANNEL).unwrap();
            let handled =
                crate::services::discord::tmux_restart_handoff::start_restart_handoff_from_state(
                    ChannelId::new(CHANNEL),
                    &recorder.http,
                    &shared,
                    &ProviderKind::Codex,
                    state,
                    "saved older partial",
                )
                .await;
            assert!(handled, "{:?}", recorder.calls());
            let marker = crate::services::discord::turn_bridge::stale_inflight_message("");
            {
                let calls = recorder.calls();
                let expected = [
                    ("DELETE", format!("/channels/{CHANNEL}/messages/9425802")),
                    ("DELETE", format!("/channels/{CHANNEL}/messages/9425801")),
                    ("PATCH", format!("/channels/{CHANNEL}/messages/{MESSAGE}")),
                    ("POST", format!("/channels/{CHANNEL}/messages")),
                ];
                assert_eq!(calls.len(), expected.len(), "{calls:?}");
                for (call, (method, tail)) in calls.iter().zip(&expected) {
                    assert!(
                        call.route.starts_with(method) && call.route.ends_with(tail.as_str()),
                        "{calls:?}"
                    );
                }
            }
            assert_eq!(
                recorder.contents(),
                [marker.clone(), marker],
                "rejected edit, then one visible marker"
            );
            assert!(matches!(
                super::claim_replace_continuation_rollback(&key),
                super::ReplaceContinuationRollbackClaim::None
            ));
            assert!(inflight::load_inflight_state(&ProviderKind::Codex, CHANNEL).is_none());
        })
        .await;
    }

    /// A 403/50005 edit (anchor authored by another bot) is a definite non-delivery, so the
    /// marker is posted fresh instead of the row closing with no notice.
    #[tokio::test(flavor = "current_thread")]
    async fn foreign_author_restart_marker_edit_reposts_once() {
        const CHANNEL: u64 = 9_425_072;
        let shared = crate::services::discord::make_shared_data_for_tests();
        let recorder = start_rejecting_foreign_edits(CHANNEL).await;
        let marker = crate::services::discord::turn_bridge::stale_inflight_message("");
        let cleared = super::replace_with_restart_marker(
            &recorder.http,
            ChannelId::new(CHANNEL),
            MessageId::new(9_425_912),
            &marker,
            &shared,
        )
        .await;
        assert!(cleared, "{:?}", recorder.calls());
        assert_eq!(
            recorder.contents(),
            [marker.clone(), marker],
            "rejected edit, then one post"
        );
    }
}
