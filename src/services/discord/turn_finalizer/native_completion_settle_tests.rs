use super::*;
use crate::services::discord::turn_view_reconciler::TurnViewTarget;
use poise::serenity_prelude::MessageId;

pub(super) fn queued_view(
    fixture: &CompletionFixture,
    shared: &SharedData,
    row: &inflight::InflightTurnState,
) -> TurnViewTarget {
    let target = TurnViewTarget::intake_user_message(
        ChannelId::new(row.channel_id),
        MessageId::new(row.user_msg_id),
    );
    let view = fixture.root.join(format!(
        "discord_turn_view_reconciler/intake_user_message/{}-{}.json",
        row.channel_id, row.user_msg_id
    ));
    crate::services::discord::runtime_store::atomic_write(
        &view,
        &json!({
            "version": 2, "provider": "claude", "kind": "intake_user_message",
            "channel_id": row.channel_id, "message_id": row.user_msg_id,
            "owner_generation": row.born_generation, "owner_turn_id": turn(&row),
            "applied": "queued", "identity_label": "intake", "token_hash": shared.token_hash,
        })
        .to_string(),
    )
    .unwrap();
    target
}

pub(super) async fn classifier_refusal(fixture: &CompletionFixture) -> (usize, usize) {
    for case in ["replaced", "observe"] {
        assert_eq!(refusal_case(fixture, case).await, (1, 0), "{case}");
    }
    refusal_case(fixture, "original").await
}

async fn refusal_case(fixture: &CompletionFixture, case: &str) -> (usize, usize) {
    use super::super::terminal::{EFFECT_NAMESPACE, effect_fixture_for, effect_store};
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::discord::turn_finalizer::native_effects::{
        NativeEffectPorts, capture_classifier_result, capture_result,
    };
    use crate::services::tui_o::cutover::test_override::force_channels;
    use crate::services::turn_orchestrator::native_settlement::{self as owner, EffectReason};

    let observe = case == "observe";
    let generation = if case == "original" { 1 } else { 2 };
    let shared = fixture.shared(generation);
    let channel = 1_430_000_000_000_008_748 + 10 * (generation - 1 + u64::from(observe));
    let _owned = force_channels(&[(channel, ClaudeTui)]);
    let f = effect_fixture_for(
        &fixture.root.join(format!("refusal-{case}.json")),
        channel,
        Some(generation),
    );
    let (key, actor) = b2b_active(&f, &shared).await;
    let mut row = b2b_row(&f);
    row.runtime_kind = Some(ClaudeTui);
    inflight::save_inflight_state(&row).unwrap();
    let row = inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel).unwrap();
    let f = if observe {
        effect_fixture_for(&fixture.root.join("refusal-follower.json"), channel, None)
    } else {
        f
    };
    let mut marker = row.clone();
    marker.user_msg_id = f.ticket.key["identity"]["primary"].as_u64().unwrap();
    marker.born_generation = f.ticket.key["identity"]["queued_generation"]
        .as_u64()
        .unwrap();
    let target = queued_view(fixture, &shared, &marker);
    let member = format!(
        "{}\n",
        json!({
            "type":"user","uuid":"own","sessionId":"native","message":{"role":"user","content":"한국어 원본 입력"}
        })
    );
    let refusal = format!(
        "{}\n",
        json!({
            "type":"system","subtype":"model_refusal_no_fallback","uuid":"blocked","sessionId":"native",
            "isSidechain":false,"content":"","refusedUserMessageUuid":"own"
        })
    );
    let opening = member.len() as u64;
    let end = opening + refusal.len() as u64;
    std::fs::write(
        &f.ticket.source.as_ref().unwrap().transcript,
        member + &refusal,
    )
    .unwrap();
    let evidence = Evidence::completed_for_test(
        EFFECT_NAMESPACE.into(),
        f.ticket.clone(),
        opening,
        (opening, opening, end),
        "own".into(),
        Disposition::Cancelled,
    );
    let runtime = fixture.root.parent().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(runtime).unwrap();
    let (mut store, id) = effect_store(&authority, runtime, &f, &evidence);
    let work = if observe {
        let prepared = NativePrepared::capture(
            &f.history,
            EFFECT_NAMESPACE,
            f.ticket.clone(),
            TurnKey::new(key.channel_id, marker.user_msg_id, marker.born_generation),
            None,
            &shared,
        )
        .await
        .unwrap();
        prepared.any_key(&f.history).unwrap();
        let source = f.ticket.source.as_ref().unwrap();
        let batch = Observation {
            binding: SourceBinding {
                channel_id: channel,
                provider: ShadowProvider::Claude,
                source: SourceId {
                    session_id: source.session_id.clone(),
                    path: source.transcript.clone(),
                    dev: source.file[0],
                    ino: source.file[1],
                },
            },
            generation: 1,
            binding_seq: 1,
            revision: 1,
            through: end,
            registrations_fingerprint:
                crate::services::tui_o::writer::input_facts::native::registrations_fingerprint(
                    &f.history.native_classification_registrations().unwrap(),
                )
                .unwrap(),
            devices: vec![],
            terminal: None,
            receipts: vec![],
            evidence: vec![evidence],
        };
        prepared
            .admit(&batch, &batch, 0, &source.target, &f.history, &shared)
            .await
            .unwrap()
    } else {
        NativeCleanup::effect_fixture(evidence, key, actor.clone(), row.clone()).unwrap()
    };
    let waiting = owner::AttemptId {
        namespace: id.namespace.clone(),
        key: "waiting-after-refusal".into(),
    };
    store
        .apply(
            store.settlement().epoch(),
            owner::SettlementEvent::Plan {
                attempt: waiting.clone(),
                ticket: owner::Ticket {
                    input: marker.user_msg_id + 1,
                    generation: 1,
                },
                frame: owner::Frame {
                    hash: owner::FrameHash::Sha256([3; 32]),
                    offset: 0,
                },
                attribution: None,
            },
        )
        .unwrap();
    store.wait_commit().unwrap();
    assert!(matches!(
        capture_result(store.settlement(), &id, &work)
            .unwrap()
            .1
            .reason,
        EffectReason::Outcome
    ));
    assert!(capture_classifier_result(store.settlement(), &id, &work, [opening + 1, end]).is_err());
    let (command, capture) =
        capture_classifier_result(store.settlement(), &id, &work, [opening, end]).unwrap();
    assert_eq!(
        capture.reason,
        EffectReason::ClassifierRefused {
            notice_key: "own#safety_classifier".into()
        }
    );
    let port = NativeEffectPorts::new(&shared, Some(&work));
    for index in 0..2 {
        store
            .publish_effect(id.clone(), command.clone(), capture.clone())
            .await
            .unwrap();
        if index == 0 {
            if case == "replaced" {
                let mut next = row.clone();
                next.turn_nonce = Some("after-refusal".into());
                next.hosted_execution_nonce = Some("next-execution".into());
                inflight::save_inflight_state(&next).unwrap();
                assert!(on_disk(channel).unwrap().save_generation > row.save_generation);
            }
            assert_eq!(
                port.dispatch(&mut store, &id).await.unwrap(),
                Some(owner::EffectStep::CloseRefusal)
            );
        }
        while port.dispatch(&mut store, &id).await.unwrap().is_some() {}
    }
    if observe {
        let state = shared.mailbox(key.channel_id).snapshot().await;
        assert!(Arc::ptr_eq(&actor, state.cancel_token.as_ref().unwrap()));
        assert_eq!(
            on_disk(channel).unwrap().save_generation,
            row.save_generation
        );
        assert!(!store.settlement().queue_eligible(&id));
    }
    if case == "replaced" {
        assert_eq!(
            on_disk(channel).unwrap().turn_nonce.as_deref(),
            Some("after-refusal")
        );
    }
    let original = shared.turn_view_reconciler.ops();
    let ops = original.iter().filter(|op| op.target == target);
    assert!(matches!(
        store.settlement().attempt(&waiting).unwrap().phase,
        owner::AttemptPhase::Planned { .. }
    ));
    let posted: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(posted, 0);
    (
        ops.clone().filter(|op| op.emoji == '⏳' && !op.add).count(),
        ops.filter(|op| op.emoji == '✅' && op.add).count(),
    )
}

pub(super) async fn queued_t2_clear(fixture: &CompletionFixture) -> Vec<i64> {
    use super::super::terminal::{EFFECT_NAMESPACE, effect_fixture_at, effect_store};
    use crate::services::discord::turn_finalizer::native_effects::{
        NativeEffectPorts, capture_result,
    };
    use crate::services::turn_orchestrator::native_settlement as owner;
    let runtime = fixture.root.parent().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(runtime).unwrap();
    let mut counts = Vec::new();
    for executed in [false, true] {
        let channel = 8691000 + u64::from(executed);
        let shared = fixture.shared(1);
        let f = effect_fixture_at(&fixture.root.join(format!("t2-{channel}.json")), channel);
        let (key, actor) = b2b_active(&f, &shared).await;
        let row = b2b_row(&f);
        let evidence = proof_in(
            &f,
            EFFECT_NAMESPACE,
            Some("queued T2"),
            Disposition::Executed,
        );
        let (mut store, id) = effect_store(&authority, runtime, &f, &evidence);
        let work = NativeCleanup::effect_fixture(evidence, key, actor, row.clone()).unwrap();
        let (command, capture) = capture_result(store.settlement(), &id, &work).unwrap();
        if executed {
            store
                .publish_effect(id.clone(), command.clone(), capture.clone())
                .await
                .unwrap();
        }
        let owner = store.settlement();
        let attribution = owner.attempt(&id).unwrap().attribution.as_ref().unwrap();
        let removed = owner::ClearTargets {
            originals: [key.user_msg_id + 1].into_iter().collect(),
            ..Default::default()
        };
        let episode = owner::ClearEpisode {
            attempt: id.clone(),
            episode: attribution.owning_episode.clone().unwrap(),
            target: attribution.key.attempt.target.clone(),
        };
        let fence = owner::ClearFence {
            request: uuid::Uuid::new_v4(),
            epoch: owner.epoch(),
            revision: owner.revision(),
            episode: Some(episode.clone()),
            targets: removed.clone(),
            selector: owner::SelectorExpectation::VerifiedAbsent,
        };
        let epoch = owner.epoch();
        store
            .apply(
                epoch,
                owner::SettlementEvent::Clear(owner::ClearEvent::Fence(Box::new(fence))),
            )
            .unwrap();
        store.wait_commit().unwrap();
        let permit = store.settlement().clear_permit().unwrap();
        assert!(!store.settlement().clear_removal_ready());
        if !executed {
            let mut cancelled = capture.clone();
            cancelled.proof = None;
            store
                .publish_effect(
                    id.clone(),
                    owner::Command::CommitControl(owner::Control::Cancelled { row: None }),
                    cancelled,
                )
                .await
                .unwrap();
            store
                .apply(
                    epoch,
                    owner::SettlementEvent::Clear(owner::ClearEvent::Ack(
                        permit,
                        owner::ClearAck::Cancelled,
                    )),
                )
                .unwrap();
            store.wait_commit().unwrap();
            assert!(
                store
                    .publish_effect(id.clone(), command, capture)
                    .await
                    .is_err()
            );
        }
        let port = NativeEffectPorts::new(&shared, Some(&work));
        while port.dispatch(&mut store, &id).await.unwrap().is_some() {}
        assert_eq!(store.settlement().pending_effects().count(), 0);
        assert!(store.settlement().clear_removal_ready());
        let mut other = episode.clone();
        other.target.execution_nonce = "successor".into();
        assert!(
            store
                .apply(
                    epoch,
                    owner::SettlementEvent::Clear(owner::ClearEvent::Ack(
                        permit,
                        owner::ClearAck::Host(owner::ClearHostResult::Ended(other)),
                    ))
                )
                .is_err()
        );
        for ack in [
            owner::ClearAck::Removed(removed.clone()),
            owner::ClearAck::Selector(owner::SelectorResult::VerifiedAbsent),
        ] {
            store
                .apply(
                    epoch,
                    owner::SettlementEvent::Clear(owner::ClearEvent::Ack(permit, ack)),
                )
                .unwrap();
            store.wait_commit().unwrap();
        }
        drop(store);
        let mut store = owner::ChannelStore::open(
            &authority,
            runtime,
            EFFECT_NAMESPACE,
            channel,
            Default::default(),
        )
        .unwrap();
        let epoch = store.settlement().epoch();
        let new_permit = store.settlement().clear_permit().unwrap();
        assert_ne!(new_permit, permit);
        let old_host = owner::SettlementEvent::Clear(owner::ClearEvent::Ack(
            permit,
            owner::ClearAck::Host(owner::ClearHostResult::Ended(episode.clone())),
        ));
        assert!(store.apply(epoch, old_host).is_err());
        let progress = store.settlement().clear_fence().unwrap();
        assert_eq!(
            progress.selector_result(),
            Some(owner::SelectorResult::VerifiedAbsent)
        );
        assert!(!progress.confirmed());
        store
            .commit_clear(owner::ClearEvent::Ack(
                new_permit,
                owner::ClearAck::Host(owner::ClearHostResult::Ended(episode)),
            ))
            .await
            .unwrap();
        let clear = store.settlement().clear_fence().unwrap();
        assert_eq!(clear.discarded(), Some(&removed.originals));
        assert!(clear.confirmed());
        assert!(!store.settlement().queue_eligible(&id));
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM session_transcripts WHERE turn_id = $1")
                .bind(turn(&row))
                .fetch_one(&fixture.pool)
                .await
                .unwrap();
        counts.push(count);
    }
    counts
}
