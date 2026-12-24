use super::*;
use crate::services::tui_o::{channel_policy, cutover::test_override};

// Cleanup reach is O only where O owns the channel or its transcript turns, unknown where ownership
// is undecided, and Legacy for every released, deferred, pending or unselected channel.
#[test]
fn cleanup_reach_leaves_undecided_channels_unknown_and_released_ones_legacy() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::tui_o::channel_policy::{Adoption, BootChannels};
    use CleanupReach::{Legacy, O, Unknown};
    let both = |channel, expected| assert_eq!(cleanup_reach(channel), expected, "{channel}");
    both(8_480_001, Legacy);
    let config = serde_json::from_value(serde_json::json!({
        "server": {}, "tui_o": {"writer": {"channels": [8_480_011]}},
        "agents": [{"id": "w", "name": "W", "channels": {
            "claude": {"id": "8480011", "runtime": "tui"}, "codex": {"id": "8480012", "runtime": "tui"}
        }}],
    }))
    .unwrap();
    for (state, expected) in [(Adoption::Committed, O), (Adoption::Held, O)] {
        let boot = BootChannels::validate(&config).unwrap().adopted(state);
        let _boot = test_override::force_boot(boot);
        both(8_480_011, expected);
        both(8_480_099, Legacy);
        assert_eq!(cleanup_reach(8_480_012), Legacy, "unselected TUI");
    }
    {
        let _empty = test_override::force_channels(&[]);
        both(8_480_011, Legacy);
    }
    let _pending = test_override::force_candidates(&[
        (8_480_021, ClaudeTui),
        (8_480_022, ClaudeTui),
        (8_480_023, ClaudeTui),
    ]);
    let candidate = |c| test_override::with_channels(|boot| boot?.candidate(c).cloned()).unwrap();
    candidate(8_480_021).release_for_test(8_480_021);
    assert!(candidate(8_480_022).defer_for_test(8_480_022));
    for channel in [8_480_021, 8_480_022, 8_480_023] {
        both(channel, Legacy);
    }
    assert_eq!(
        candidate(8_480_023).peek(),
        Adoption::Pending,
        "a peek keeps it pending"
    );
    test_override::with_channels(|boot| {
        boot.unwrap()
            .record_child_fixture(&crate::services::tui_o::store::Initialized {
                initial_binding_seq: None,
                channel: 8_480_024,
                sources: Vec::new(),
                initial_anchor: 0,
                build_digest: "fixture".into(),
                at: chrono::Utc::now(),
                policy_parent: Some(99),
            })
    });
    both(8_480_024, Unknown);
    let _transcript = crate::services::tui_o::turn_mode::TestConfirmation::new(8_480_021);
    both(8_480_021, O);
}

// A routine process result goes out through Legacy on a child whose store O is retiring, and the
// retirement goes on as it was.

fn policy_log() -> (tempfile::NamedTempFile, tracing::subscriber::DefaultGuard) {
    let log = tempfile::NamedTempFile::new().unwrap();
    crate::logging::test_capture::pin_callsite_interest();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_max_level(tracing::Level::ERROR)
        .with_writer(log.reopen().unwrap())
        .finish();
    (log, tracing::subscriber::set_default(subscriber))
}

fn pending_thread(channel: u64, parent: u64) -> channel_policy::Candidate {
    let thread = serde_json::from_value(serde_json::json!({
        "id":channel.to_string(), "parent_id":parent.to_string(), "type":11, "name":"fixture"
    }))
    .unwrap();
    assert!(crate::services::tui_o::cutover::record_thread_child(
        &thread, true
    ));
    test_override::with_channels(|boot| {
        let boot = boot.unwrap();
        boot.child(channel).unwrap().unwrap().candidate
    })
}

fn policy_halted(channel: u64) -> bool {
    crate::services::tui_o::alarm::health_reasons().contains(&format!("tui_o:halted:{channel}"))
}

fn identity_errors(log: &tempfile::NamedTempFile, channel: u64) -> usize {
    std::fs::read_to_string(log.path())
        .unwrap()
        .lines()
        .filter(|line| {
            line.contains("tui_o output identity held")
                && line.contains("reason=IdentityHeld")
                && line.contains(&format!("channel_id={channel}"))
        })
        .count()
}

#[tokio::test(start_paused = true)]
async fn five_first_thread_claims_resolve_without_a_halt_or_identity_error() {
    use RuntimeHandoffKind::CodexTui;
    let parent = 9_879_001;
    let _boot = test_override::force_channels(&[(parent, CodexTui)]);
    let (log, _tracing) = policy_log();
    for channel in parent + 1..=parent + 5 {
        let candidate = pending_thread(channel, parent);
        let claim = || peek_o_owns_tui_output_for_channel(channel, Some(CodexTui));
        assert_eq!(claim(), Err(IdentityError::ChildHeld));
        assert!(!policy_halted(channel));
        assert_eq!(identity_errors(&log, channel), 0);
        tokio::time::advance(std::time::Duration::from_secs(4)).await;
        assert!(candidate.confirm_store_for_test());
        if channel != parent + 5 {
            assert_eq!(claim(), Ok(true));
        }
        tokio::time::advance(std::time::Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert!(!policy_halted(channel));
        assert_eq!(identity_errors(&log, channel), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn only_a_continuous_child_hold_escalates_at_the_grace_deadline() {
    use RuntimeHandoffKind::CodexTui;
    use std::time::Duration;
    let (parent, channel) = (9_879_011, 9_879_012);
    let _boot = test_override::force_channels(&[(parent, CodexTui)]);
    let (log, _tracing) = policy_log();
    let candidate = pending_thread(channel, parent);
    let claim = || peek_o_owns_tui_output_for_channel(channel, Some(CodexTui));
    assert_eq!(claim(), Err(IdentityError::ChildHeld));
    tokio::time::advance(Duration::from_secs(4)).await;
    assert!(candidate.confirm_store_for_test());
    assert_eq!(claim(), Ok(true));
    *candidate.lock() = channel_policy::Adoption::Pending;
    let shared = test_override::shared_channels();
    let off_runtime = std::thread::spawn(move || {
        let _boot = shared();
        peek_o_owns_tui_output_for_channel(channel, Some(CodexTui))
    });
    assert_eq!(off_runtime.join().unwrap(), Err(IdentityError::ChildHeld));
    assert_eq!(
        peek_o_owns_tui_output_for_channel(parent, None),
        Err(IdentityError::UnknownKind)
    );
    assert!(policy_halted(parent));
    assert_eq!(identity_errors(&log, parent), 1);
    tokio::time::advance(Duration::from_millis(4999)).await;
    tokio::task::yield_now().await;
    assert!(!policy_halted(channel));
    assert_eq!(identity_errors(&log, channel), 0);
    assert_eq!(claim(), Err(IdentityError::ChildHeld));
    tokio::time::advance(Duration::from_millis(1)).await;
    tokio::task::yield_now().await;
    assert!(policy_halted(channel));
    assert_eq!(identity_errors(&log, channel), 1);
    assert_eq!(claim(), Err(IdentityError::ChildHeld));
    assert_eq!(identity_errors(&log, channel), 1);
}
