use super::*;
use crate::domain::human_input::native_source::Episode;
use crate::services::turn_orchestrator::queued_head::{HeadPhase, v2_types::AttemptRef};

pub(super) fn legacy(
    namespace: &str,
    channel: u64,
    registration: AttemptRef,
    frame: Frame,
) -> LegacyEvidence {
    LegacyEvidence {
        namespace: namespace.into(),
        channel,
        registration,
        frame,
        owning_episode: None,
        queue: None,
        pre_key_discard: None,
        any_key: false,
        not_sent: false,
        source: None,
        verified_receipts: vec![],
        outcome: None,
        withdrawal_notice: false,
        cleanup_complete: false,
    }
}

fn record(nonce: &str) -> LegacyEvidence {
    let key = serde_json::from_value(serde_json::json!({
        "identity":{"primary":42,"queued_generation":5,"sources":[
            {"message_id":42,"queued_generation":5},
            {"message_id":43,"queued_generation":2}
        ]},
        "attempt":{"nonce":nonce,"provider":"codex","source":{"kind":"pre_source"},
            "target":{"host":"tmux","owner":"test","root":"/test","execution_nonce":"run"}}
    }))
    .unwrap();
    let mut record = legacy("codex", CHANNEL, key, Frame { hash: 7, offset: 0 });
    record.owning_episode = Some(Episode {
        user_message_id: 42,
        turn_nonce: "turn".into(),
        generation: 91,
        extra: Default::default(),
    });
    record
}

#[test]
fn may_have_sent_suppresses_not_sent_and_preserves_all_source_generations() {
    let mut uncertain = record("uncertain");
    uncertain.queue = Some((uncertain.registration.clone(), HeadPhase::MayHaveSent));
    let mut sibling = record("refused");
    sibling.not_sent = true;
    let mut state = ChannelSettlement::new(CHANNEL, EPOCH, Budget::default());
    let batch = SettlementEvent::ImportEvidence(vec![sibling, uncertain.clone()]);
    durable(&mut state, batch).unwrap();
    let saved = state.attempt(&id("uncertain")).unwrap();
    assert_eq!(
        saved.ticket,
        Ticket {
            input: 42,
            generation: 5
        }
    );
    let evidence = saved.attribution.as_ref().unwrap();
    assert_eq!(evidence.identity, uncertain.registration.identity);
    assert_eq!(evidence.owning_episode, uncertain.owning_episode);
    assert!(matches!(saved.phase, AttemptPhase::Keyed { .. }));
    assert!(matches!(
        state.attempt(&id("refused")).unwrap().phase,
        AttemptPhase::NotSent { .. }
    ));
    assert!(!state.input_not_sent(42));
    run(&mut state, "uncertain", Command::BindSource(handle(1))).unwrap();
    run(
        &mut state,
        "uncertain",
        Command::RecordReceipt(receipt(1, 20)),
    )
    .unwrap();
    assert_eq!(
        state.provenance(&source(1), ReceiptKind::User, 20),
        Provenance::Attempt(id("uncertain"))
    );
}

#[test]
fn only_exact_pre_key_proof_releases_a_legacy_reservation() {
    let mut reserved = record("reserved");
    reserved.queue = Some((reserved.registration.clone(), HeadPhase::Reserved));
    let mut abandoned = record("discard");
    abandoned.pre_key_discard = Some(abandoned.registration.clone());
    let mut refused = record("refused");
    refused.not_sent = true;
    let mut state = ChannelSettlement::new(CHANNEL, EPOCH, Budget::default());
    durable(
        &mut state,
        SettlementEvent::ImportEvidence(vec![abandoned, refused]),
    )
    .unwrap();
    assert!(matches!(
        state.attempt(&id("discard")).unwrap().phase,
        AttemptPhase::Abandoned { .. }
    ));
    assert!(state.input_not_sent(42));
    durable(&mut state, SettlementEvent::ImportEvidence(vec![reserved])).unwrap();
    assert!(matches!(
        state.attempt(&id("reserved")).unwrap().phase,
        AttemptPhase::Keyed { .. }
    ));
    assert!(!state.input_not_sent(42));
}

#[test]
fn conflicting_or_unnamed_evidence_blocks_the_whole_candidate() {
    let original = record("same");
    let mut changed = original.clone();
    changed.registration.identity.sources[1].queued_generation += 1;
    let mut unnamed = record("");
    unnamed.not_sent = true;
    let mut foreign = record("foreign");
    foreign.pre_key_discard = Some(original.registration.clone());
    let mut contradictory = record("keyed");
    contradictory.not_sent = true;
    contradictory.any_key = true;
    let mut unknown = record("held");
    unknown.queue = Some((unknown.registration.clone(), HeadPhase::Unknown));
    unknown.not_sent = true;
    let mut synthetic = record("unproven");
    synthetic.outcome = Some(Outcome {
        disposition: Disposition::Executed,
        range: Some([20, 21]),
    });
    let mut orphan = record("orphan");
    orphan.cleanup_complete = true;
    for conflict in [
        changed,
        unnamed,
        foreign,
        contradictory,
        unknown,
        synthetic,
        orphan,
    ] {
        let mut state = ChannelSettlement::new(CHANNEL, EPOCH, Budget::default());
        let batch = SettlementEvent::ImportEvidence(vec![original.clone(), conflict]);
        assert_eq!(state.apply(EPOCH, batch), Err(Refusal::ImportBlocked));
        assert!(state.attempt(&id("same")).is_none());
        assert_eq!(plan(&mut state, "same", 42, 1), Ok(Some(1)));
    }
}

#[test]
fn verified_cleanup_keeps_exclusive_receipt_and_input_ownership() {
    let mut settled = record("owner");
    settled.any_key = true;
    settled.source = Some(handle(1));
    settled.verified_receipts.push(receipt(1, 20));
    let outcome = Outcome {
        disposition: Disposition::Executed,
        range: Some([20, 21]),
    };
    settled.outcome = Some(outcome);
    settled.cleanup_complete = true;
    let mut state = ChannelSettlement::new(CHANNEL, EPOCH, Budget::default());
    let mut duplicate = settled.clone();
    duplicate.registration.attempt.nonce = "other".into();
    duplicate.frame.hash += 1;
    duplicate.registration.identity.primary = 9;
    duplicate.registration.identity.sources[0].message_id = 9;
    duplicate.owning_episode = None;
    let conflict = SettlementEvent::ImportEvidence(vec![settled.clone(), duplicate]);
    assert_eq!(state.apply(EPOCH, conflict), Err(Refusal::ImportBlocked));
    assert_eq!(
        state.provenance(&source(1), ReceiptKind::User, 20),
        Provenance::Unknown
    );
    let unresolved = record("same-frame");
    durable(
        &mut state,
        SettlementEvent::ImportEvidence(vec![settled, unresolved]),
    )
    .unwrap();
    let phase = &state.attempt(&id("owner")).unwrap().phase;
    assert!(matches!(phase, AttemptPhase::CleanupDone { .. }));
    assert_eq!(phase.outcome(), Some(outcome));
    assert_eq!(
        state.provenance(&source(1), ReceiptKind::User, 20),
        Provenance::Attempt(id("owner"))
    );
    plan(&mut state, "retry", 42, 8).unwrap();
    assert_eq!(
        run(&mut state, "retry", Command::MarkKeyed),
        Err(Refusal::InputDelivered("owner".into()))
    );
}
