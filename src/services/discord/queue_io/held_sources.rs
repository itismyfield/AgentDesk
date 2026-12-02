use super::super::recovery_known_ids::RecoveryKnownIdArm;

/// Ids a read-only V2 queue file keeps stay known, so catch-up never takes them again on a binary
/// that cannot write that file; an id with no remaining delivery obligation lets the frontier pass.
pub async fn merge_v2_held_sources(
    shared: &crate::services::discord::SharedData,
    channel: poise::serenity_prelude::ChannelId,
    arms: &mut std::collections::HashMap<u64, RecoveryKnownIdArm>,
    ids: &mut std::collections::HashSet<u64>,
) -> Result<(), String> {
    use RecoveryKnownIdArm::{Queued, V2Delivered};
    let held = crate::services::turn_orchestrator::v2_held_sources;
    let held = held(&shared.provider, &shared.token_hash, channel)?;
    // Let an exact owner reconcile its pending admission by ticket after storage recovers.
    let persistence = crate::services::discord::queue_dispatch::persistence_context(
        shared,
        &shared.provider,
        channel,
    );
    let (path, namespace) = crate::services::turn_orchestrator::v2_queue(&persistence, channel)?;
    let pending =
        match crate::services::turn_orchestrator::ChannelMailboxRegistry::global_handle(channel) {
            Some(mailbox) => {
                mailbox
                    .v2_read(move |owner| {
                        Ok(owner.is_some_and(|owner| {
                            owner.path == path
                                && owner.snapshot.namespace.as_deref() == Some(namespace.as_str())
                                && owner.pending.is_some()
                        }))
                    })
                    .await?
            }
            None => false,
        };
    let owed = held
        .owed
        .into_iter()
        .filter(|_| !pending)
        .map(|id| (id, Queued));
    let delivered = held.delivered.into_iter().map(|id| (id, V2Delivered));
    for (id, arm) in owed.chain(delivered) {
        arms.entry(id).or_insert(arm);
        ids.insert(id);
    }
    Ok(())
}
