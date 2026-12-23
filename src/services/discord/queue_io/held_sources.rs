use super::super::recovery_known_ids::RecoveryKnownIdArm;

pub async fn merge_v2_held_sources(
    shared: &crate::services::discord::SharedData,
    channel: poise::serenity_prelude::ChannelId,
    arms: &mut std::collections::HashMap<u64, RecoveryKnownIdArm>,
    ids: &mut std::collections::HashSet<u64>,
) {
    use RecoveryKnownIdArm::{Queued, V2Delivered};
    let committed = match shared.mailbox_peek(channel) {
        Some(mailbox) => mailbox
            .v2_request(|slot| Ok(slot.as_ref().map(|owner| owner.snapshot.held_sources())))
            .await
            .ok()
            .flatten(),
        None => None,
    };
    let held = committed.unwrap_or_else(|| {
        crate::services::turn_orchestrator::v2_held_sources(
            &shared.provider,
            &shared.token_hash,
            channel,
        )
    });
    let owed = held.owed.into_iter().map(|id| (id, Queued));
    let delivered = held.delivered.into_iter().map(|id| (id, V2Delivered));
    for (id, arm) in owed.chain(delivered) {
        arms.entry(id).or_insert(arm);
        ids.insert(id);
    }
}
