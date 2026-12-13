use super::*;
use crate::services::tui_o::cutover::test_override;

// A claimed Legacy body stays counted against its channel's adoption until its transport is done,
// a held one until the caller drops it; O's channel, a peek and an unclaimed send count nothing.
#[tokio::test(flavor = "current_thread")]
async fn an_unready_tui_body_cannot_start_a_legacy_send() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::tui_o::channel_policy::{Adoption, Candidate};
    let claim = |channel| Some(BodyClaim::new(channel, Some(ClaudeTui)));
    let candidate = |channel| -> Candidate {
        test_override::with_channels(|boot| boot?.candidate(channel).cloned()).unwrap()
    };
    let _pending = test_override::force_candidates(&[(61, ClaudeTui), (62, ClaudeTui)]);
    for channel in [61, 62] {
        let pending = candidate(channel);
        assert_eq!(
            claim_then_send(claim(channel), || async {
                panic!("unready TUI sent over Legacy")
            })
            .await,
            Err::<BodySend<()>, _>(IdentityError::WriterUnready)
        );
        assert_eq!(pending.sends(), (0, 0));
        assert_eq!(pending.peek(), Adoption::Pending);
    }
    let _owned = test_override::force_channels(&[(63, ClaudeTui)]);
    let owned = claim_then_send_held(claim(63), || async {}).await;
    assert!(matches!(owned, Ok((BodySend::OwnedByO, None))));
    assert_eq!(
        candidate(63).sends(),
        (0, 0),
        "O's channel reserves no Legacy send"
    );
}

#[test]
fn typed_tui_selection_does_not_take_antigravity_or_headless_recovery() {
    use crate::services::tui_o::channel_policy::BootChannels;
    let config = serde_json::from_value(serde_json::json!({
        "server": {},
        "agents": [{"id": "m3", "name": "mixed", "channels": {
            "claude": {"id": "624801", "runtime": "tui"},
            "codex": {"id": "624802", "runtime": "tui"},
            "antigravity": {"id": "624803", "runtime": "process"}
        }}]
    }))
    .unwrap();
    let _boot = test_override::force_boot(BootChannels::validate(&config).unwrap());
    assert!(super::super::tui_output_channel(624801));
    assert!(super::super::tui_output_channel(624802));
    assert!(!super::super::tui_output_channel(624803));
    assert!(!super::super::tui_output_channel(624804));
}

#[test]
fn only_the_verified_existing_process_child_can_send_while_the_writer_waits_for_init() {
    use crate::services::tui_o::channel_policy::{Adoption, Candidate};
    let existing = Candidate::existing_child();
    let new = Candidate::new(Adoption::Pending);
    let origin = std::panic::Location::caller();
    assert!(new.claim_process_body(704, origin).is_none());
    let claim = existing.claim_process_body(703, origin).unwrap();
    assert_eq!(claim.reason, ClaimReason::ProcessBeforeInit);
    assert!(!claim.owned && claim.send.is_some());
    assert_eq!(existing.sends(), (1, 0));
    assert_eq!(existing.peek(), Adoption::Pending);
    drop(claim);
    assert_eq!(existing.sends(), (1, 1));
    assert!(existing.confirm_store());
    let claim = existing.claim_process_body(703, origin).unwrap();
    assert_eq!(claim.reason, ClaimReason::OwnedByO);
}

#[test]
fn claim_reason_follows_gate_returns_without_changing_ownership() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    let observed = |channel| {
        test_override::with_channels(|snapshot| {
            decide_with_snapshot(
                snapshot,
                channel,
                Use::Body,
                None,
                Evidence::default(),
                || Some(ClaudeTui),
            )
        })
    };
    {
        let _empty = test_override::force_channels(&[]);
        let answer = observed(0).unwrap();
        assert!(!answer.owned);
        assert!(format!("{answer:?}").contains("reason: EmptySelection"));
    }
    {
        let _owned = test_override::force_channels(&[(701, ClaudeTui)]);
        let answer = observed(702).unwrap();
        assert!(!answer.owned);
        assert!(format!("{answer:?}").contains("reason: NonMember"));
        let answer = observed(701).unwrap();
        assert!(answer.owned);
        assert!(format!("{answer:?}").contains("reason: OwnedByO"));
    }
    let _foreign = test_override::force_foreign(&[(701, ClaudeTui)], "other-node");
    assert_eq!(observed(701).unwrap_err(), IdentityError::WriterUnready);
}

// Cleanup reach is O only where O owns the channel or its transcript turns, unknown where ownership
// is undecided, and Legacy for every released, deferred, pending or unselected channel.
#[test]
fn cleanup_reach_leaves_unready_selected_channels_unknown() {
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    use crate::services::tui_o::channel_policy::{Adoption, BootChannels};
    use CleanupReach::{Legacy, O, Unknown};
    let both = |channel, expected| {
        for kind in [None, Some(ClaudeTui)] {
            assert_eq!(cleanup_reach(channel, kind), expected, "{channel} {kind:?}");
        }
    };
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
        assert_eq!(
            cleanup_reach(8_480_012, Some(CodexTui)),
            Legacy,
            "unselected TUI"
        );
        assert_eq!(
            cleanup_reach(8_480_011, Some(CodexTui)),
            Unknown,
            "kind mismatch"
        );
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
    for channel in [8_480_021, 8_480_022, 8_480_023] {
        both(channel, Unknown);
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
#[tokio::test(flavor = "current_thread")]
async fn a_routine_process_result_posts_on_a_retiring_child() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    let (parent, channel) = (8_372_631, 8_372_632);
    let _boot = test_override::force_channels(&[(parent, ClaudeTui)]);
    let thread = serde_json::from_value(serde_json::json!({
        "id": channel.to_string(), "parent_id": parent.to_string(), "type": 11, "name": "fixture"
    }))
    .unwrap();
    assert!(crate::services::tui_o::cutover::record_thread_child(
        &thread, false
    ));
    let boot = crate::services::tui_o::cutover::boot_snapshot().unwrap();
    let candidate = boot.child(channel).unwrap().unwrap().candidate;
    assert!(candidate.confirm_store_for_test());
    let ticket = boot.child_retirement_ticket(channel).unwrap();
    assert!(boot.begin_child_retirement(&ticket));
    let claim = BodyClaim::process_thread(channel, Ok((parent, ClaudeTui))).direct(false);
    let sent = claim_then_send_at(BodySite::BridgeHeadless, Some(claim), || async {}).await;
    assert_eq!(sent, Ok(BodySend::Sent(())));
    assert_eq!(candidate.sends(), (1, 1));
    assert!(boot.child_dormant(channel));
}
