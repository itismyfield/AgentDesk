use crate::services::turn_orchestrator::ChannelMailboxSnapshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryKnownIdArm {
    Queued,
    AbsorbedActiveTurn,
    ActiveTurn,
    Dispatched,
    V2Delivered,
    InjectedObserved,
    InjectedUnconfirmed,
}

fn recovery_known_id_arms(
    snapshot: &ChannelMailboxSnapshot,
) -> std::collections::HashMap<u64, RecoveryKnownIdArm> {
    let mut arms = std::collections::HashMap::new();
    for absorbed in &snapshot.active_absorbed_source_ids {
        arms.insert(absorbed.get(), RecoveryKnownIdArm::AbsorbedActiveTurn);
    }
    if let Some(active_id) = snapshot.active_user_message_id {
        arms.insert(active_id.get(), RecoveryKnownIdArm::ActiveTurn);
    }
    arms
}

#[cfg(any(test, feature = "test-support"))]
pub fn recovery_known_message_ids(
    snapshot: &ChannelMailboxSnapshot,
) -> std::collections::HashSet<u64> {
    recovery_known_id_arms(snapshot).into_keys().collect()
}

pub fn recovery_known_arms_and_ids(
    snapshot: &ChannelMailboxSnapshot,
) -> (
    std::collections::HashMap<u64, RecoveryKnownIdArm>,
    std::collections::HashSet<u64>,
) {
    let arms = recovery_known_id_arms(snapshot);
    let ids = arms.keys().copied().collect();
    (arms, ids)
}

#[cfg(test)]
mod recovery_known_message_ids_tests {
    use super::*;
    use poise::serenity_prelude::MessageId;

    const ACTIVE: u64 = 1_567_184_533_400_000_014;
    const ABSORBED: u64 = 1_567_184_533_400_000_000;

    #[test]
    fn each_source_reports_its_own_arm() {
        let snapshot = ChannelMailboxSnapshot {
            active_user_message_id: Some(MessageId::new(ACTIVE)),
            active_absorbed_source_ids: vec![MessageId::new(ABSORBED)],
            ..Default::default()
        };
        let arms = recovery_known_id_arms(&snapshot);
        assert_eq!(arms.get(&ACTIVE), Some(&RecoveryKnownIdArm::ActiveTurn));
        assert_eq!(
            arms.get(&ABSORBED),
            Some(&RecoveryKnownIdArm::AbsorbedActiveTurn)
        );
    }

    #[test]
    fn known_ids_are_exactly_the_arm_map_keys() {
        let snapshot = ChannelMailboxSnapshot {
            active_user_message_id: Some(MessageId::new(ACTIVE)),
            active_absorbed_source_ids: vec![MessageId::new(ABSORBED)],
            ..Default::default()
        };
        let (arms, ids) = recovery_known_arms_and_ids(&snapshot);
        assert_eq!(ids, recovery_known_message_ids(&snapshot));
        assert_eq!(
            arms.keys()
                .copied()
                .collect::<std::collections::HashSet<_>>(),
            ids
        );
    }

    #[test]
    fn active_turn_outranks_a_stale_queue_entry_for_the_same_id() {
        let snapshot = ChannelMailboxSnapshot {
            active_user_message_id: Some(MessageId::new(ACTIVE)),
            active_absorbed_source_ids: vec![MessageId::new(ACTIVE)],
            ..Default::default()
        };
        assert_eq!(
            recovery_known_id_arms(&snapshot).get(&ACTIVE),
            Some(&RecoveryKnownIdArm::ActiveTurn)
        );
    }
}

#[cfg(test)]
mod relay_state_contract_refs {
    #[test]
    fn contract_symbols_exist() {
        let _ = super::recovery_known_arms_and_ids;
        let _ = crate::services::turn_orchestrator::queued_head::v2_types::SnapshotV2::held_sources;
    }
}
