use super::probe_hooks::{PROBES, ProbeOverride};
use super::*;

struct ProbeGuard;

impl Drop for ProbeGuard {
    fn drop(&mut self) {
        PROBES.with(|slot| slot.borrow_mut().take());
    }
}

fn probe_runtime_watcher(
    session: Option<&str>,
    pane: PaneLiveness,
    activity_recent: bool,
) -> (bool, Vec<(&'static str, String)>) {
    probe_with_nested_call(session, pane, activity_recent, || {})
}

fn probe_with_nested_call(
    session: Option<&str>,
    pane: PaneLiveness,
    activity_recent: bool,
    nested: impl FnOnce(),
) -> (bool, Vec<(&'static str, String)>) {
    PROBES.with(|slot| {
        assert!(slot.borrow().is_none());
        slot.replace(Some(ProbeOverride {
            pane,
            activity_recent,
            calls: Vec::new(),
        }));
    });
    let _guard = ProbeGuard;
    let state = watcher_state(session);
    nested();
    let result = runtime_watcher_is_proven_dead(&state);
    let calls = PROBES.with(|slot| slot.borrow_mut().take().unwrap().calls);
    (result, calls)
}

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

#[test]
fn runtime_watcher_nested_probes_are_isolated() {
    let (dead, calls) =
        probe_with_nested_call(Some("  outer\t"), PaneLiveness::Live, false, || {
            let (dead, calls) =
                probe_runtime_watcher(Some("inner"), PaneLiveness::ProbeError, false);
            assert!(!dead);
            assert_eq!(calls, [("pane", "inner".to_owned())]);
        });
    assert!(dead);
    assert_eq!(
        calls,
        [
            ("pane", "outer".to_owned()),
            ("activity", "outer".to_owned())
        ]
    );
}

#[test]
fn runtime_watcher_proven_dead_preserves_probe_error() {
    for activity_recent in [false, true] {
        let (dead, calls) = probe_runtime_watcher(
            Some(" \twatcher-test\n"),
            PaneLiveness::ProbeError,
            activity_recent,
        );
        assert!(!dead, "activity_recent={activity_recent}");
        assert_eq!(calls, [("pane", "watcher-test".to_owned())]);
    }
}

// The warm sweeper's dead-watcher reap reads the stored rows before it unlinks: a found legacy

#[test]
fn runtime_watcher_proven_dead_skips_probes_without_session() {
    for session in [None, Some(""), Some(" \t\r\n"), Some("\u{2003}")] {
        let (dead, calls) = probe_runtime_watcher(session, PaneLiveness::DeadOrAbsent, false);
        assert!(calls.is_empty(), "session {session:?}: {calls:?}");
        assert!(!dead, "session {session:?}");
    }
}
