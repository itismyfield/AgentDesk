use super::*;

pub(super) async fn arm(
    mailbox: &ChannelMailboxHandle,
    key: &AttemptRef,
    channel: u64,
    now: u64,
) -> Result<
    (
        crate::services::turn_orchestrator::queued_head::v2::EffectPermit,
        Settled,
    ),
    ColdFailure,
> {
    let other = |detail: String| ColdFailure::BeforeLeaf(BeforeEffect::Other(detail));
    let attempt = key.clone();
    let (namespace, permit) = mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            let namespace = owner.snapshot.namespace.clone();
            let namespace = namespace.ok_or("missing namespace")?;
            Ok((namespace, owner.arm_bootstrap(&attempt, now)))
        })
        .await
        .map_err(other)?;
    let permit = permit.map_err(ColdFailure::BeforeLeaf)?;
    let identity = serde_json::to_value(key).map_err(|error| other(error.to_string()))?;
    let ticket_key = history::Key::from(&identity);
    let ticket = history::native::Ticket {
        source: existing_source(key, &ticket_key),
        key: ticket_key,
        channel_id: channel,
        extra: Default::default(),
        owning_episode: None,
    };
    Ok((permit, Settled::Unowned(namespace, Box::new(ticket))))
}
