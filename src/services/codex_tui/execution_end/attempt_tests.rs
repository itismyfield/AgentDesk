use super::attempt;
use crate::services::session_host;

const CHANNEL: u64 = 7_410;

fn generation(pane: &str) -> u64 {
    session_host::with_tmux_source_authority(pane, |authority| {
        attempt::generation(CHANNEL, authority)
    })
}

fn install(pane: &str, epoch: u64, end_id: &str) -> bool {
    session_host::with_tmux_source_authority(pane, |authority| {
        attempt::install_ticket(CHANNEL, authority, epoch, end_id)
    })
}

fn take(pane: &str, id: &attempt::AttemptId) -> Option<String> {
    session_host::with_tmux_source_authority(pane, |authority| {
        attempt::take_ticket_under(id, authority)
    })
}

fn pane() -> String {
    format!("a1-cap-{}", uuid::Uuid::new_v4().simple())
}

#[test]
fn process_restart_discards_pending_tickets_and_rejects_the_previous_generation() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    attempt::reset_for_tests();
    let pane = format!("a1-restart-{}", uuid::Uuid::new_v4().simple());
    let old_epoch = generation(&pane);
    assert_ne!(old_epoch, 0);
    assert!(install(&pane, old_epoch, "before-restart"));
    assert_eq!(
        attempt::ticket(CHANNEL, &pane).as_deref(),
        Some("before-restart")
    );

    attempt::reset_for_tests();
    assert_eq!(attempt::ticket(CHANNEL, &pane), None);
    assert!(!install(&pane, old_epoch, "restored-ticket"));
    let new_epoch = generation(&pane);
    assert_ne!(new_epoch, 0);
    assert_ne!(new_epoch, old_epoch);
    assert!(!install(&pane, old_epoch, "restored-ticket"));
    assert!(install(&pane, new_epoch, "after-restart"));
    assert_eq!(
        attempt::ticket(CHANNEL, &pane).as_deref(),
        Some("after-restart")
    );
    attempt::reset_for_tests();
}

#[test]
fn first_dispatch_claim_is_typed_once_and_cannot_leak_through_a_resume_or_refusal() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    attempt::reset_for_tests();
    let pane = &pane();
    assert!(install(pane, generation(pane), "first-end"));
    {
        let _dispatch = attempt::begin(Some(CHANNEL), Some(pane));
        let id = attempt::current(CHANNEL, pane).unwrap();
        assert_eq!(
            attempt::ticket(CHANNEL, pane),
            None,
            "begin must consume its ticket"
        );
        assert_eq!(take(pane, &id).as_deref(), Some("first-end"));
        assert_eq!(take(pane, &id), None);
    }
    {
        let _later_fresh = attempt::begin(Some(CHANNEL), Some(pane));
        let id = attempt::current(CHANNEL, pane).unwrap();
        assert_eq!(
            take(pane, &id),
            None,
            "later fresh must not reuse first dispatch's End"
        );
    }
    assert!(install(pane, generation(pane), "refused-end"));
    drop(attempt::begin(Some(CHANNEL), Some(pane)));
    let _later = attempt::begin(Some(CHANNEL), Some(pane));
    let id = attempt::current(CHANNEL, pane).unwrap();
    assert_eq!(
        take(pane, &id),
        None,
        "a refusal still consumes its first attempt"
    );
}
