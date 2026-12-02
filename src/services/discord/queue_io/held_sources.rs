use super::super::recovery_known_ids::RecoveryKnownIdArm;
use crate::services::turn_orchestrator::{
    ChannelMailboxRegistry,
    pending_queue_persistence::{v2_held_sources, v2_held_sources_in},
    v2_queue,
};

/// Ids a read-only V2 queue file keeps stay known, so catch-up never takes them again on a binary
/// that cannot write that file; an id with no remaining delivery obligation lets the frontier pass.
pub async fn merge_v2_held_sources(
    shared: &crate::services::discord::SharedData,
    channel: poise::serenity_prelude::ChannelId,
    arms: &mut std::collections::HashMap<u64, RecoveryKnownIdArm>,
    ids: &mut std::collections::HashSet<u64>,
) -> Result<(), String> {
    use RecoveryKnownIdArm::{Queued, V2Delivered};
    let persistence = crate::services::discord::queue_dispatch::persistence_context(
        shared,
        &shared.provider,
        channel,
    );
    let (path, namespace) = v2_queue(&persistence, channel)?;
    let installed = match ChannelMailboxRegistry::global_handle(channel) {
        Some(mailbox) => {
            mailbox
                .v2_read(move |owner| {
                    Ok(owner
                        .filter(|owner| {
                            owner.path == path
                                && owner.snapshot.namespace.as_deref() == Some(namespace.as_str())
                        })
                        .map(|owner| {
                            owner
                                .require_confirmed_snapshot()
                                .map(|()| v2_held_sources_in(&owner.snapshot))
                        }))
                })
                .await?
        }
        None => None,
    };
    let held = match installed {
        Some(Ok(held)) => held,
        None => v2_held_sources(&shared.provider, &shared.token_hash, channel)?,
        Some(Err(_)) => {
            // Storage must be readable before intake retries. Only the owner can reconcile its
            // pending ticket or reject a stale write, so the file alone supplies no scan evidence.
            v2_held_sources(&shared.provider, &shared.token_hash, channel)?;
            return Ok(());
        }
    };
    let owed = held.owed.into_iter().map(|id| (id, Queued));
    let delivered = held.delivered.into_iter().map(|id| (id, V2Delivered));
    for (id, arm) in owed.chain(delivered) {
        arms.entry(id).or_insert(arm);
        ids.insert(id);
    }
    Ok(())
}
