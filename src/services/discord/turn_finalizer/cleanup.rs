use std::sync::Arc;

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
    pub(in crate::services::discord) channel_id: u64,
    pub message_id: u64,
    pub(in crate::services::discord) source: &'static str,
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
