use super::*;
use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;
use adk_test_support::test_support::wait::{WAIT_CAP, await_within};

#[tokio::test]
async fn native_8148_p2_gc_keeps_boot_debt_after_an_unconfirmed_terminal_phase() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().join("runtime");
    let f = Fixture::at(root.join("injected_frames.json"), 81489952, true);
    f.history
        .note_native_any_key("native-fixture", &f.ticket)
        .unwrap();
    let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = 2;
    let plan = BootInputs::prepare(&root, 2).unwrap();
    let key = plan.inputs[0].key;
    let mut ledger = HashMap::new();
    super::restore(plan.inputs, RestoreStep::Register, &shared, &mut ledger)
        .await
        .unwrap();
    let old = Instant::now()
        .checked_sub(COMPLETION_ADMISSION_TTL + std::time::Duration::from_secs(1))
        .unwrap();
    let entry = ledger.get_mut(&key.exact_key()).unwrap();
    entry.phase = Phase::Finalized;
    entry.finalized_at = Some(old);
    entry.completion_admission.native_input = Some(true);
    let ordinary = TurnKey::new(ChannelId::new(81489953), 81489954, 2);
    let mut settled = LedgerEntry::registered(
        ordinary,
        ProviderKind::Claude,
        RelayOwnerKind::None,
        None,
        CompletionAdmissionPlan::Immediate,
        None,
    );
    settled.phase = Phase::Finalized;
    settled.finalized_at = Some(old);
    ledger.insert(ordinary.exact_key(), settled);
    super::super::super::reconcile::reconcile(&mut ledger, &mut HashMap::new(), &shared).await;
    assert!(ledger.contains_key(&key.exact_key()));
    assert!(!ledger.contains_key(&ordinary.exact_key()));
    let entry = ledger.get(&key.exact_key()).unwrap();
    assert_eq!(entry.native_boot_inputs.len(), 1);
    assert!(
        entry
            .native_boot_inputs
            .values()
            .all(|input| !input.settled)
    );
    let known = Arc::clone(entry.native_boot_inputs.values().next().unwrap());
    for _ in 0..2 {
        let (ack, rx) = oneshot::channel();
        super::super::handle(
            FinalizeMsg::NativeInputs {
                channel: key.channel_id,
                ack,
            },
            &mut ledger,
        )
        .await;
        let (live, restored) = await_within(rx, WAIT_CAP).await.unwrap();
        assert!(live.is_empty());
        assert_eq!(restored.len(), 1);
        assert!(Arc::ptr_eq(&known, &restored[0]));
    }
    let (ack, rx) = oneshot::channel();
    super::super::handle(
        FinalizeMsg::NativeBootReady {
            channel: key.channel_id,
            ack,
        },
        &mut ledger,
    )
    .await;
    assert!(!await_within(rx, WAIT_CAP).await.unwrap());
    let actual = f
        .history
        .native_settlement("native-fixture", &f.ticket)
        .unwrap();
    assert!(actual.outcome.is_none());
    assert!(!actual.cleanup_complete);
}

#[tokio::test]
async fn native_8148_control_not_sent_restores_original_without_native_boot_debt() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().join("runtime");
    let f = Fixture::at(root.join("injected_frames.json"), 81489750, true);
    let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = 1;
    let e = f.ticket.owning_episode.as_ref().unwrap();
    let key = TurnKey::new(
        ChannelId::new(f.ticket.channel_id),
        e.user_message_id,
        e.generation,
    )
    .with_episode_nonce(Some(&e.turn_nonce));
    let actor = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        e.turn_nonce.clone(),
    )));
    await_within(
        shared.mailbox(key.channel_id).restore_active_turn(
            actor.clone(),
            serenity::model::id::UserId::new(7),
            serenity::model::id::MessageId::new(e.user_message_id),
        ),
        WAIT_CAP,
    )
    .await;
    shared
        .turn_finalizer
        .register_start(key, ProviderKind::Claude, RelayOwnerKind::None, &shared);
    let custody = await_within(
        super::super::Handle::prepare(
            &shared,
            key,
            Some(actor.clone()),
            f.history.clone(),
            "native-fixture".into(),
            f.ticket.clone(),
        ),
        WAIT_CAP,
    )
    .await
    .unwrap();
    let (ack, rx) = oneshot::channel();
    shared
        .turn_finalizer
        .tx
        .send(FinalizeMsg::NativeKeyed {
            key,
            input: serde_json::to_string(&("native-fixture", &f.ticket.key)).unwrap(),
            keyed: false,
            history: f.history.clone(),
            shared: shared.clone(),
            ack,
        })
        .unwrap();
    await_within(rx, WAIT_CAP).await.unwrap().unwrap();
    let stored = f
        .history
        .native_settlement("native-fixture", &f.ticket)
        .unwrap();
    assert!(stored.outcome.is_none());
    assert!(!stored.cleanup_complete);
    assert_eq!(stored.extra["not_sent"], true);
    let plan = BootInputs::prepare(&root, e.generation + 1).unwrap();
    assert!(plan.inputs.is_empty());
    let finish = await_within(
        shared.mailbox(key.channel_id).finish_turn_if_token(
            Some(actor),
            crate::services::discord::queue_persistence_context(
                &shared,
                &ProviderKind::Claude,
                key.channel_id,
            ),
        ),
        WAIT_CAP,
    )
    .await;
    assert!(matches!(
        finish,
        crate::services::turn_orchestrator::TokenFinish::Finished(_)
    ));
    assert!(
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .outcome
            .is_none()
    );
    drop(custody);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rolled_back_attempt_still_proves_no_key_after_a_restart() {
    use crate::services::claude_tui::owner_input::{force_pre_key_hold_for_test, vetoed};
    use crate::services::discord::queue_io::input_owner::effect::{Completion, run};
    use crate::services::discord::queue_io::input_owner::refusal::{Cause, NoKey};
    use crate::services::tui_input::human_frame::history::v2::native::{Episode, Ticket};
    use crate::services::turn_orchestrator::{
        ChannelMailboxRegistry, QueuePersistenceContext, v2_queue,
    };
    use serde_json::json;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().join("runtime");
    let channel = ChannelId::new(8_459_901);
    let _switch = force_pre_key_hold_for_test(channel.get());
    let fixture = Fixture::at(root.join("warm-source.json"), channel.get(), true);
    let persistent = QueuePersistenceContext::new(&ProviderKind::Claude, "unkeyed", None);
    let (path, namespace) = v2_queue(&persistent, channel).unwrap();
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(channel);
    mailbox.v2_adopt(path, namespace.clone()).await.unwrap();
    let id = 8_000_000_000_008_459u64;
    let original = serde_json::from_value(json!({
        "author_id":7,"message_id":id,"channel_id":channel.get(),"source_message_ids":[id],
        "queued_generation":1,"text":"original no-key prompt",
    }))
    .unwrap();
    mailbox
        .v2_admit_ticket(original, "unkeyed".into())
        .await
        .unwrap();
    let mut attempt = fixture.ticket.key["attempt"].clone();
    attempt["target"]["root"] = json!("/test");
    let input = mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            owner.reserve(
                serde_json::from_value(attempt).unwrap(),
                serde_json::from_value(json!({
                    "frame":"original no-key prompt","digest":"fixture","attribution":{}
                }))
                .unwrap(),
            )?;
            Ok(owner.json()?["head_injection"].clone())
        })
        .await
        .unwrap();
    let key = json!({"identity":input["identity"],"attempt":input["attempt"]});
    let history = Registry::at(root.join("injected_frames.json"));
    history.prepare(&namespace, &input).unwrap();
    let ticket = Ticket {
        source: Some(history.source(&namespace, &key).unwrap()),
        key,
        channel_id: channel.get(),
        extra: Default::default(),
        owning_episode: Some(Episode {
            user_message_id: id,
            turn_nonce: "owner-episode".into(),
            generation: 1,
            extra: Default::default(),
        }),
    };
    history.prepare_native(&namespace, &ticket).unwrap();
    let record = history.native_boot_record(&namespace, &ticket).unwrap();
    inflight::persist_native_boot_record_off_worker(root.clone(), record)
        .await
        .unwrap();
    assert_eq!(
        run(
            &mailbox,
            Arc::new(|| 1_000),
            Box::new(|_| {
                vetoed("Modal");
                Ok(Completion::Held(NoKey::new(Cause::Modal, "Modal")))
            })
        )
        .await,
        Ok(Completion::NotSent(NoKey::new(Cause::Modal, "Modal")))
    );
    // The native record is still the pre-settlement copy when boot loads it.
    assert!(
        history
            .native_settlement(&namespace, &ticket)
            .unwrap()
            .extra
            .get("not_sent")
            .is_none()
    );
    let cancelled = mailbox
        .cancel_queued_primary_message(serenity::model::id::MessageId::new(id), persistent.clone())
        .await;
    assert!(cancelled.removed.is_some() && cancelled.persistence_error.is_none());
    drop((mailbox, registry));
    let boot = BootInputs::prepare_off_worker(root, 2).await.unwrap();
    assert!(
        boot.inputs.is_empty(),
        "exact owner proof opens the native boot gate"
    );
    assert_eq!(
        history
            .native_settlement(&namespace, &ticket)
            .unwrap()
            .extra["not_sent"],
        true
    );
}

#[test]
fn a_current_generation_boot_record_holds_only_its_own_channel() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().join("runtime");
    let path = root.join("injected_frames.json");
    let kept = Fixture::at(path.clone(), 81489955, true);
    let neighbor = Fixture::at(path, 81489956, false);
    for f in [&kept, &neighbor] {
        f.history
            .note_native_any_key("native-fixture", &f.ticket)
            .unwrap();
    }
    let log = tempfile::NamedTempFile::new().unwrap();
    crate::logging::test_capture::pin_callsite_interest();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .without_time()
        .with_ansi(false)
        .with_writer(log.reopen().unwrap())
        .finish();
    let capture = tracing::subscriber::set_default(subscriber);
    let plan = BootInputs::prepare(&root, 1).unwrap();
    assert!(plan.held.contains_key(&kept.ticket.channel_id));
    assert_eq!(
        plan.inputs
            .iter()
            .map(|input| input.key.channel_id.get())
            .collect::<Vec<_>>(),
        [neighbor.ticket.channel_id]
    );
    assert!(
        !kept
            .history
            .native_settlement("native-fixture", &kept.ticket)
            .unwrap()
            .cleanup_complete
    );
    drop(capture);
    let evidence = std::fs::read_to_string(log.path()).unwrap();
    assert!(evidence.contains("IsolatedItemSkipped"), "{evidence}");
    assert!(
        evidence.contains(&kept.ticket.channel_id.to_string()),
        "{evidence}"
    );
}
