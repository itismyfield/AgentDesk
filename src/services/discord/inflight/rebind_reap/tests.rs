use super::*;

fn watcher_state(session: Option<&str>) -> InflightTurnState {
    InflightTurnState::new(
        ProviderKind::Codex,
        1,
        None,
        0,
        0,
        0,
        String::new(),
        None,
        session.map(str::to_owned),
        None,
        None,
        0,
    )
}

#[test]
fn rebind_reap_requires_matching_owner_and_no_progress_at_expiry() {
    use RelayOwnerKind::{None as Unowned, SessionBoundRelay, StandbyRelay, Unknown, Watcher};
    let mut state = watcher_state(None);
    state.rebind_origin = true;
    state.turn_source = TurnSource::ExternalAdopted;
    state.rebind_origin_deadline_secs = Some(60);
    for (owner, legacy, eligible) in [
        (Unowned, false, (false, true)),
        (Watcher, true, (true, false)),
        (Unowned, true, (true, false)),
        (StandbyRelay, false, (false, false)),
        (SessionBoundRelay, false, (false, false)),
        (Unknown, false, (false, false)),
    ] {
        state.relay_owner_kind = owner;
        state.watcher_owns_live_relay = legacy;
        for (age, birth, start, last, due) in [
            (59, Some(2), Some(7), 7, false),
            (60, Some(2), Some(7), 7, true),
            (59, Some(1), Some(7), 7, true),
            (60, Some(1), Some(7), 8, false),
            (59, None, None, 7, false),
            (60, None, None, 7, true),
        ] {
            state.rebind_origin_birth_generation = birth;
            state.turn_start_offset = start;
            state.last_offset = last;
            let watcher = dead_watcher_rebind_structurally_reapable(&state, age, 2);
            let abandoned = should_reap_abandoned_rebind_origin(&state, age, 2);
            let expected = if due { eligible } else { (false, false) };
            assert_eq!(
                (watcher, abandoned),
                expected,
                "{owner:?}/{legacy}: {age} {birth:?} {start:?} {last}"
            );
        }
    }
}
