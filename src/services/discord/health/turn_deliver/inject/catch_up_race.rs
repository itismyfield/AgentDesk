//! What a confirmed queued source leaves behind: its terminal, its cleared markers and its receipt.
use super::*;
use crate::services::discord::turn_view_reconciler::{TurnViewIdentity, TurnViewTarget};
use crate::services::turn_orchestrator::SourceMessageQueuedGeneration;
use std::time::Instant;

pub(super) async fn confirmed(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    sources: &[SourceMessageQueuedGeneration],
) {
    let http = shared.serenity_http_or_token_fallback();
    for source in sources {
        inject_disposition::note_terminal(
            provider,
            channel,
            Some(source.message_id),
            InjectionOutcome::Observed,
            Instant::now(),
        );
        record_terminal(
            provider,
            channel,
            source.message_id,
            InjectionOutcome::Observed,
        )
        .await;
        if let Some(http) = &http {
            for emoji in crate::services::discord::queue_reactions::QUEUE_PENDING_REACTION_EMOJIS {
                crate::services::discord::queue_marker::note_removed_queued_generation(
                    shared,
                    http,
                    channel,
                    source.message_id,
                    emoji,
                    source.queued_generation,
                    "busy_inject_confirmed",
                )
                .await;
            }
        }
    }
}

/// Uses the live receipt marker after a queued source is confirmed and its pending markers cleared.
pub(super) async fn mark_confirmed(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    sources: &[SourceMessageQueuedGeneration],
) {
    let Some(http) = shared.serenity_http_or_token_fallback() else {
        return;
    };
    for source in sources {
        let target = TurnViewTarget::intake_user_message(channel, source.message_id);
        shared
            .turn_view_reconciler
            .note_confirmed_injection(
                shared,
                provider,
                target,
                TurnViewIdentity::IntakeHttp(http.clone()),
            )
            .await;
    }
}
