use super::*;
#[cfg(unix)]
use crate::services::discord::queue_io::input_owner::refusal::Attempt;

#[cfg(unix)]
pub(super) async fn note_unsent_front(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    originals: &[crate::services::turn_orchestrator::PendingQueueItem],
    result: &Attempt,
) {
    note_busy_result_routed(shared, provider, channel, originals, &[], result, false).await;
}

#[cfg(unix)]
pub(super) async fn note_busy_result(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    originals: &[crate::services::turn_orchestrator::PendingQueueItem],
    fallback: &[String],
    result: &Attempt,
) {
    note_busy_result_routed(shared, provider, channel, originals, fallback, result, true).await;
}

#[cfg(unix)]
async fn note_busy_result_routed(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    originals: &[crate::services::turn_orchestrator::PendingQueueItem],
    fallback: &[String],
    result: &Attempt,
    resolve_missing_parent: bool,
) {
    use crate::services::discord::turn_view_reconciler::{
        TurnViewIdentity, TurnViewOwner, TurnViewTarget,
    };
    let canonical_sources = |item: &crate::services::turn_orchestrator::PendingQueueItem| {
        crate::services::turn_orchestrator::pending_queue_item_to_intervention(
            item.clone(),
            std::time::SystemTime::now(),
            std::time::Instant::now(),
        )
        .source_message_queued_generations()
    };
    let mut sources: Vec<_> = originals
        .iter()
        .flat_map(canonical_sources)
        .map(|source| {
            (
                source.message_id,
                source.queued_generation,
                source.route.and_then(|route| route.parent),
            )
        })
        .collect();
    if originals.is_empty() {
        sources.extend(
            fallback
                .iter()
                .filter_map(|id| id.parse().ok())
                .map(|id| (MessageId::new(id), shared.restart.current_generation, None)),
        );
    }
    let mut seen = std::collections::HashSet::new();
    for (message, generation, parent) in sources {
        if !seen.insert(message) {
            continue;
        }
        let resolve = super::super::super::resolve_thread_parent;
        let parent = match (result, parent, shared.gateway_io()) {
            (Err(_), None, Some(ctx))
                if resolve_missing_parent
                    && !super::super::intake_gate::busy_inject::queued_head_covers(
                        channel, None,
                    ) =>
            {
                resolve(&ctx, channel).await.map(|(id, _)| id)
            }
            (_, parent, _) => parent,
        };
        let target = TurnViewTarget::intake_user_message(channel, message);
        let identity = TurnViewIdentity::IntakeShared;
        let view = &shared.turn_view_reconciler;
        let Err(error) = result else {
            view.note_confirmed_injection(shared, provider, target, identity)
                .await;
            continue;
        };
        let routed = !resolve_missing_parent
            || super::super::intake_gate::busy_inject::queued_head_covers(channel, parent);
        let warn_unrouted = || {
            tracing::warn!(
                reason = "busy_inject_result_not_routed",
                channel_id = channel.get(),
                message_id = message.get(),
                queued_generation = generation,
                "busy retry failed outside the queued-head gate"
            )
        };
        if error.proof().no_key() {
            let queued = shared
                .mailbox(channel)
                .v2_request(move |slot| {
                    Ok(slot.as_ref().is_some_and(|owner| {
                        owner
                            .snapshot
                            .items
                            .iter()
                            .flat_map(canonical_sources)
                            .any(|source| {
                                source.message_id == message
                                    && source.queued_generation == generation
                            })
                    }))
                })
                .await;
            match queued {
                Ok(true) if routed => {
                    let owner = TurnViewOwner::for_message(channel, message, generation);
                    view.note_queue_marker_added(
                        shared,
                        target,
                        owner,
                        identity,
                        '📬',
                        "busy_inject_handback",
                    )
                    .await;
                }
                Ok(true) => tracing::debug!(
                    channel_id = channel.get(),
                    message_id = message.get(),
                    queued_generation = generation,
                    "unsent busy input remains queued"
                ),
                Ok(false) if !routed => warn_unrouted(),
                Ok(false) => {}
                Err(_) => tracing::warn!(
                    reason = "busy_inject_queue_lookup_failed",
                    channel_id = channel.get(),
                    message_id = message.get(),
                    queued_generation = generation,
                    "could not verify queued source after an unsent busy retry"
                ),
            }
        } else if routed {
            view.note_untracked_reaction_added(
                shared,
                target,
                identity,
                '❓',
                "busy_inject_unconfirmed",
            )
            .await;
        } else {
            warn_unrouted();
        }
    }
}
