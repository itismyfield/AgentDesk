use super::*;

pub(super) type Item<'a> = (&'a Registration, Option<&'a Entry>, &'a native::Settlement);

pub(super) fn settlement_items(
    state: &Snapshot,
    include_abandoned: bool,
) -> impl Iterator<Item = Item<'_>> {
    let registrations = state
        .live
        .iter()
        .map(|b| (&b.registration, Some(&b.entry)))
        .chain(state.planned.iter().map(|r| (r, None)))
        .chain(
            state
                .passive
                .iter()
                .filter(move |p| include_abandoned || p.state != collision::ABANDONED)
                .filter_map(|p| p.registration.as_ref().map(|r| (r, p.entry.as_ref()))),
        );
    registrations.filter_map(|(registration, entry)| {
        registration
            .native_settlement
            .as_ref()
            .map(|s| (registration, entry, s))
    })
}

fn evidence_open(settlement: &native::Settlement) -> bool {
    settlement.outcome.is_none() && !settlement.cleanup_complete && !settlement.not_sent()
}

pub(super) fn evidence_item(
    (registration, entry, settlement): Item<'_>,
) -> Result<native::Shared, String> {
    settlement.validate_for_other_channel(registration)?;
    let open = evidence_open(settlement);
    Ok(Arc::new(native::EvidenceRegistration {
        devices: Vec::new(),
        namespace: registration.namespace.clone(),
        absorbed_membership: None,
        candidate: open && !settlement.extra.contains_key("foreign_prompt_barrier"),
        not_sent: settlement.not_sent(),
        barrier: match open {
            true => settlement.known_barrier(&registration.namespace)?,
            false => None,
        },
        ticket: settlement.ticket.clone(),
        frame_hash: registration.frame.class_hash.clone(),
        exact_frame_hash: registration.frame.hash.clone(),
        receipts: entry
            .into_iter()
            .flat_map(|e| e.events.iter())
            .filter(|e| matches!(e.kind.as_str(), "user" | "command"))
            .filter_map(|e| e.row.clone())
            .collect(),
    }))
}
