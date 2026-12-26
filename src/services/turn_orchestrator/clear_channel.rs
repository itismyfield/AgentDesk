//! The mailbox `Clear` arm: release the active turn, drain the queue, its head and
//! reservation, and report every discarded inbound id.

use poise::serenity_prelude::{ChannelId, MessageId};

use super::{
    ChannelMailboxState, ClearChannelResult, QueuePersistenceContext, queued_head,
    release_active_turn_anchor,
};

pub(super) fn clear_and_signal(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: QueuePersistenceContext,
    active: ActivePolicy,
) -> ClearChannelResult {
    let result = clear_channel_state(state, channel_id, persistence, active);
    if active == ActivePolicy::Release
        && !result.persistence.failed.contains(&"queue_read_only")
        && !result.persistence.failed.contains(&"native_input")
    {
        super::mark_turn_finished_signal_done(channel_id);
    }
    result
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ActivePolicy {
    Release,
    Preserve,
}

/// What a clear could not write: each write runs again once after a failure.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClearPersistence {
    /// Writes whose retry landed.
    pub retried: Vec<&'static str>,
    /// Writes that failed twice; a restart may restore what they would have removed.
    pub failed: Vec<&'static str>,
    /// Durable input could not be counted, or the mailbox did not answer.
    pub count_unknown: bool,
    /// The running turn's ids with its absorbed sources and a starting turn's: never waiting.
    pub not_waiting: Vec<MessageId>,
}

pub(super) fn refused(reason: &'static str) -> ClearChannelResult {
    ClearChannelResult {
        persistence: ClearPersistence {
            failed: vec![reason],
            count_unknown: true,
            ..Default::default()
        },
        ..Default::default()
    }
}

pub(super) fn clear_channel_state(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: QueuePersistenceContext,
    active: ActivePolicy,
) -> ClearChannelResult {
    if active == ActivePolicy::Release
        && let Err(error) = state.permit_ordinary_release()
    {
        tracing::debug!(channel_id = channel_id.get(), %error, "clear native input control was refused");
        return refused("native_input");
    }
    if let Some(result) = queued_head::clear_v2_channel(state, channel_id, &persistence, active) {
        return result;
    }
    let mut result = ClearChannelResult::default();
    result.persistence.not_waiting = running_turn_ids(
        state.active_user_message_id,
        &state.active_absorbed_source_ids,
    );
    if active == ActivePolicy::Release {
        result
            .discarded_message_ids
            .extend(state.active_user_message_id);
        result.removed_token =
            release_active_turn_anchor(state, channel_id, Some(&persistence.provider));
    }
    result
}

/// The IDs a running turn holds, which a `Preserve` clear keeps.
pub(super) fn running_turn_ids(
    active: Option<MessageId>,
    absorbed: &[MessageId],
) -> Vec<MessageId> {
    active.into_iter().chain(absorbed.iter().copied()).collect()
}

#[cfg(all(test, unix))]
mod merge_tests {
    use super::*;
    use crate::services::provider::{CancelToken, ProviderKind};
    use futures::FutureExt;
    use serde_json::json;
    use std::sync::Arc;

    fn context() -> QueuePersistenceContext {
        QueuePersistenceContext::new(&ProviderKind::Claude, "merge-clear", None)
    }

    #[test]
    fn native_8148_merge_clear_admission_precedes_cold_and_adopted_owner() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        for adopted_first in [false, true] {
            let channel = ChannelId::new(8_148_987 + u64::from(adopted_first));
            let (path, namespace) = queued_head::v2_queue(&context(), channel).unwrap();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let original: super::super::PendingQueueItem = serde_json::from_value(json!({
                "author_id":7,"message_id":100,"channel_id":channel.get(),
                "source_message_ids":[100],"queued_generation":1,"text":"possibly sent"
            }))
            .unwrap();
            let identity = queued_head::v2::sources::identity(&original);
            let mut snapshot = json!({
                "version":2,"namespace":namespace,"items":[original],
                "retained_inputs":[],"terminal_identities":[],
                "head_injection":{
                    "identity":identity,"original":original,"phase":"may_have_sent",
                    "attempt":{"nonce":"input-attempt","provider":"claude",
                        "target":{"host":"herdr","owner":"owner","root":"/tmp","execution_nonce":"execution"},
                        "source":{"kind":"pre_source"}},
                    "payload":{"frame":"possibly sent","digest":"fixture",
                        "attribution":{"native_intent":{"Primary":{
                            "user_message_id":100,"turn_nonce":"turn","generation":1
                        }}}}
                }
            });
            std::fs::write(&path, serde_json::to_vec(&snapshot).unwrap()).unwrap();
            let actor = Arc::new(CancelToken::from_persisted_turn_nonce(Some("turn".into())));
            let mut state = ChannelMailboxState::default();
            state.cancel_token = Some(actor.clone());
            state.active_user_message_id = Some(MessageId::new(100));
            state.active_turn_nonce = Some("turn".into());
            if adopted_first {
                state.queued_head.set_v2_for_test(Some(
                    queued_head::v2::Owner::adopt(path.clone(), namespace).unwrap(),
                ));
            }
            let held = |path: &std::path::Path| {
                let saved: queued_head::v2_types::SnapshotV2 =
                    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
                json!([saved.items, saved.head_injection])
            };
            let before = held(&path);
            let signal = super::super::turn_finished_signal(channel);
            signal.reset();

            let refused = clear_and_signal(&mut state, channel, context(), ActivePolicy::Release);
            assert_eq!(refused.persistence.failed, ["native_input"]);
            assert!(refused.removed_token.is_none());
            assert_eq!(held(&path), before);
            assert!(Arc::ptr_eq(state.cancel_token.as_ref().unwrap(), &actor));
            assert!(signal.wait().now_or_never().is_none());
            let preserved =
                clear_and_signal(&mut state, channel, context(), ActivePolicy::Preserve);
            assert_eq!(preserved.persistence.failed, ["native_input"]);
            assert_eq!(held(&path), before);

            snapshot["head_injection"] = serde_json::Value::Null;
            std::fs::write(&path, serde_json::to_vec(&snapshot).unwrap()).unwrap();
            state.queued_head.set_v2_for_test(None);
            let cleared = clear_and_signal(&mut state, channel, context(), ActivePolicy::Release);
            assert!(cleared.persistence.failed.is_empty());
            assert!(Arc::ptr_eq(&cleared.removed_token.unwrap(), &actor));
            assert!(state.cancel_token.is_none());
            assert!(signal.wait().now_or_never().is_some());
            let after: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(after["version"], 2);
            assert_eq!(after["items"], json!([]));
            assert_eq!(after["admission_binds"], snapshot["admission_binds"]);
        }
    }
}
