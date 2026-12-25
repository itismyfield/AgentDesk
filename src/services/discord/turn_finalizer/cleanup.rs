use std::sync::Arc;

use crate::services::provider::ProviderKind;

use super::TurnKey;
use crate::services::discord::SharedData;

#[derive(Clone, Copy)]
struct ReactionCleanupRequest {
    channel_id: serenity::model::id::ChannelId,
    message_id: serenity::model::id::MessageId,
    #[cfg_attr(any(test, feature = "test-support"), allow(dead_code))]
    generation: u64,
    source: &'static str,
}

pub(super) fn schedule_input_reaction(
    shared: &Arc<SharedData>,
    key: TurnKey,
    source: &'static str,
) {
    if super::super::reaction_lifecycle::is_real_discord_message_id_value(key.user_msg_id) {
        schedule_reaction_cleanup(
            shared.clone(),
            ReactionCleanupRequest {
                channel_id: key.channel_id,
                message_id: serenity::model::id::MessageId::new(key.user_msg_id),
                generation: key.generation,
                source,
            },
        );
    }
}

/// #4024 E19: remove every dispatch-thread parent mapping whose thread points
/// at `channel_id`, returning the parent channels that lost their mapping.
///
/// The parent list is collected during `retain`, and callers must perform any
/// queue kickoffs only after this function returns. That avoids re-entering the
/// DashMap while a shard ref from the retain walk is live.
pub fn collect_and_clear_thread_parents(
    shared: &Arc<SharedData>,
    channel_id: serenity::model::id::ChannelId,
) -> Vec<serenity::model::id::ChannelId> {
    let mut parents = Vec::new();
    shared.dispatch.thread_parents.retain(|parent, thread| {
        let remove = *thread == channel_id;
        if remove {
            parents.push(*parent);
        }
        !remove
    });
    parents
}

/// #4024 E19: a thread-parent mapping removal is exactly the event that can
/// strand work queued on the parent channel by ThreadGuard, so pair every
/// removed parent with an immediate deferred idle-queue kickoff.
pub fn kickoff_thread_parents_after_finalize(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    parents: Vec<serenity::model::id::ChannelId>,
) {
    for parent in parents {
        crate::services::discord::schedule_deferred_idle_queue_kickoff_immediate(
            shared.clone(),
            provider.clone(),
            parent,
            "thread finalize parent queue kick",
        );
    }
}

/// #4198: callers snapshot before any yielding release cleanup, then remove
/// only this value so a same-channel follow-up's replacement survives.
pub fn snapshot_role_override(
    shared: &Arc<SharedData>,
    channel_id: serenity::model::id::ChannelId,
) -> Option<serenity::model::id::ChannelId> {
    shared
        .dispatch
        .role_overrides
        .get(&channel_id)
        .map(|entry| *entry.value())
}

pub async fn kick_thread_parents_after_turn_release(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::model::id::ChannelId,
) {
    let thread_parent_kickoffs = collect_and_clear_thread_parents(shared, channel_id);
    kickoff_thread_parents_after_finalize(shared, provider, thread_parent_kickoffs);
}

pub fn remove_owned_role_override(
    shared: &Arc<SharedData>,
    channel_id: serenity::model::id::ChannelId,
    owned_role_override: Option<serenity::model::id::ChannelId>,
) {
    if let Some(owned) = owned_role_override {
        shared
            .dispatch
            .role_overrides
            .remove_if(&channel_id, |_, current| *current == owned);
    }
}

fn schedule_reaction_cleanup(shared: Arc<SharedData>, request: ReactionCleanupRequest) {
    #[cfg(any(test, feature = "test-support"))]
    if record_reaction_cleanup(&request) {
        return;
    }
    super::super::task_supervisor::spawn_observed("turn_finalizer_reaction_cleanup", async move {
        if let Some(http) = shared.serenity_http_or_token_fallback() {
            let _ = super::super::turn_view_reconciler::note_intake_turn_cleared(
                &shared,
                &http,
                request.channel_id,
                request.message_id,
                request.generation,
                request.source,
            )
            .await;
        }
    });
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReactionCleanupRecord {
    pub(super) channel_id: u64,
    pub message_id: u64,
    pub(super) source: &'static str,
}

#[cfg(any(test, feature = "test-support"))]
static REACTION_CLEANUP_RECORDS: std::sync::LazyLock<
    std::sync::Mutex<Option<Vec<ReactionCleanupRecord>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

#[cfg(any(test, feature = "test-support"))]
pub fn begin_reaction_cleanup_recording() {
    *REACTION_CLEANUP_RECORDS
        .lock()
        .expect("reaction cleanup recorder lock") = Some(Vec::new());
}

#[cfg(any(test, feature = "test-support"))]
pub fn take_reaction_cleanup_records() -> Vec<ReactionCleanupRecord> {
    REACTION_CLEANUP_RECORDS
        .lock()
        .expect("reaction cleanup recorder lock")
        .take()
        .unwrap_or_default()
}

#[cfg(any(test, feature = "test-support"))]
fn record_reaction_cleanup(request: &ReactionCleanupRequest) -> bool {
    if let Some(records) = REACTION_CLEANUP_RECORDS
        .lock()
        .expect("reaction cleanup recorder lock")
        .as_mut()
    {
        records.push(ReactionCleanupRecord {
            channel_id: request.channel_id.get(),
            message_id: request.message_id.get(),
            source: request.source,
        });
    }
    true
}

#[cfg(test)]
mod tests {
    use super::super::{FinalizeOutcome, TurnKey, test_support::with_isolated_runtime_root};
    use super::*;
    use crate::services::discord::make_shared_data_for_tests;
    use crate::services::provider::CancelToken;
    use serenity::model::id::{ChannelId, MessageId, UserId};

    #[test]
    fn remove_owned_role_override_preserves_replacement_and_removes_owned_value() {
        let shared = make_shared_data_for_tests();
        let channel_id = ChannelId::new(4_198_001);
        let owned = ChannelId::new(4_198_002);
        let replacement = ChannelId::new(4_198_003);

        shared.dispatch.role_overrides.insert(channel_id, owned);
        let owned_role_override = snapshot_role_override(&shared, channel_id);
        shared
            .dispatch
            .role_overrides
            .insert(channel_id, replacement);
        remove_owned_role_override(&shared, channel_id, owned_role_override);
        assert!(
            shared
                .dispatch
                .role_overrides
                .get(&channel_id)
                .is_some_and(|current| *current == replacement),
            "cleanup for turn A must not remove turn B's replacement override"
        );

        shared.dispatch.role_overrides.insert(channel_id, owned);
        let owned_role_override = snapshot_role_override(&shared, channel_id);
        remove_owned_role_override(&shared, channel_id, owned_role_override);
        assert!(
            !shared.dispatch.role_overrides.contains_key(&channel_id),
            "cleanup must remove the override when turn A's owned value is still current"
        );
    }

    #[tokio::test]
    async fn host_termination_clears_its_own_real_input_reaction_once() {
        with_isolated_runtime_root(|| async {
            let shared = make_shared_data_for_tests();
            let channel = ChannelId::new(3_334_190);
            for (message, real) in [(940_000_000_000_191_u64, true), (191, false)] {
                let token = Arc::new(CancelToken::from_persisted_turn_nonce(Some(format!(
                    "turn-{message}"
                ))));
                shared
                    .mailbox(channel)
                    .restore_active_turn(token.clone(), UserId::new(7), MessageId::new(message))
                    .await;
                let key = TurnKey::new(channel, message, 0).with_episode_nonce(token.turn_nonce());
                for first in [true, false] {
                    begin_reaction_cleanup_recording();
                    let outcome = shared
                        .turn_finalizer
                        .submit_host_terminated(
                            key,
                            ProviderKind::Claude,
                            Arc::downgrade(&token),
                            shared.clone(),
                        )
                        .await;
                    assert_eq!(matches!(outcome, FinalizeOutcome::Finalized { .. }), first);
                    let cleared = take_reaction_cleanup_records();
                    if first && real {
                        assert_eq!(cleared.len(), 1);
                        assert_eq!(cleared[0].channel_id, channel.get());
                        assert_eq!(cleared[0].message_id, message);
                        assert_eq!(cleared[0].source, "turn_finalizer_cleanup");
                    } else {
                        assert!(cleared.is_empty(), "{message} {first}");
                    }
                }
            }
        })
        .await;
    }
}
