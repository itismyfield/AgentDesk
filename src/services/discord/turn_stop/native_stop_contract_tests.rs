use super::*;
use crate::services::discord;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, AttemptPhase, Budget, ChannelStore, Command, Control, Frame, FrameHash,
    NativeControlKind::{Cancel, Stop, Terminate},
    NativeControlResult::{Ended, InterruptAccepted, ProviderAlive, Unconfirmed},
    Refusal, SettlementEvent, SourceHandle, SourceId, StoreError, Ticket,
};
use serde_json::json;

fn commit(store: &mut ChannelStore, event: SettlementEvent) -> Option<u64> {
    let revision = store.apply(store.settlement().epoch(), event).unwrap();
    assert_eq!(store.wait_commit().unwrap(), revision);
    revision
}

fn planned(
    key: &str,
    input: u64,
    generation: u64,
    actor: &Arc<CancelToken>,
) -> (AttemptId, SettlementEvent) {
    let attempt = AttemptId {
        namespace: "claude".into(),
        key: key.into(),
    };
    let attribution = serde_json::from_value(json!({
        "key": {
            "identity": {"primary": input, "queued_generation":generation,
                "sources":[{"message_id":input,"queued_generation":generation}]},
            "attempt": {"nonce":key,"provider":"claude","source":{"kind":"pre_source"},
                "target":{"host":"herdr_core","owner":"pane","root":"/test",
                    "execution_nonce":format!("execution-{key}")}},
        },
        "owning_episode":{"user_message_id":input,"turn_nonce":actor.turn_nonce().unwrap(),
            "generation":generation}
    }))
    .unwrap();
    let event = SettlementEvent::Plan {
        attempt: attempt.clone(),
        ticket: Ticket { input, generation },
        frame: Frame {
            hash: FrameHash::LegacyBlake3(input),
            offset: 0,
        },
        attribution: Some(attribution),
    };
    (attempt, event)
}

#[test]
fn durable_native_controls_cannot_act_on_a_successor() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    std::fs::create_dir_all(runtime.path().join("runtime")).unwrap();
    let root =
        adk_runtime::services::dcserver_singleton::acquire_for_tests(runtime.path()).unwrap();
    run(async {
        for (case, kind, replace, result) in [
            (0, Stop, true, None),
            (1, Terminate, true, None),
            (2, Stop, false, Some(InterruptAccepted)),
            (3, Terminate, false, Some(Unconfirmed)),
            (4, Terminate, false, Some(Ended)),
            (5, Terminate, false, Some(ProviderAlive)),
            (6, Stop, false, Some(Unconfirmed)),
            (7, Terminate, false, Some(Unconfirmed)),
        ] {
            let channel = ChannelId::new(5_340_650_000 + case * 10);
            let open = || {
                ChannelStore::open(
                    &root,
                    runtime.path(),
                    "claude",
                    channel.get(),
                    Budget::default(),
                )
                .unwrap()
            };
            let mut store = open();
            let shared = discord::make_shared_data_for_tests();
            let old = Arc::new(CancelToken::new());
            start(&shared, channel, &old).await;
            let mailbox = shared.mailbox(channel);
            let (a, plan) = planned("a", channel.get() + 1, 1, &old);
            commit(&mut store, plan);
            commit(
                &mut store,
                SettlementEvent::Attempt {
                    attempt: a.clone(),
                    command: Command::MarkKeyed,
                },
            );
            let (waiting, plan) = planned("waiting", channel.get() + 3, 2, &old);
            commit(&mut store, plan);
            if case == 0 {
                let (cancelled, plan) = planned("cancelled", channel.get() + 4, 3, &old);
                commit(&mut store, plan);
                let owner = store.settlement();
                let reservation = owner
                    .attempt(&cancelled)
                    .unwrap()
                    .attribution
                    .as_ref()
                    .unwrap()
                    .key
                    .clone();
                let foreign = owner.cancel_queued_reservation(
                    cancelled.clone(),
                    reservation.clone(),
                    [channel.get() + 3].into(),
                );
                let exact = owner.cancel_queued_reservation(
                    cancelled.clone(),
                    reservation,
                    [channel.get() + 4].into(),
                );
                assert!(store.apply(store.settlement().epoch(), foreign).is_err());
                assert!(commit(&mut store, exact.clone()).is_some());
                assert!(commit(&mut store, exact).is_none());
                assert!(matches!(
                    store.settlement().attempt(&cancelled).unwrap().phase,
                    AttemptPhase::Abandoned { .. }
                ));
                let (_, reoffer) = planned("reoffer", channel.get() + 4, 4, &old);
                assert!(store.apply(store.settlement().epoch(), reoffer).is_err());
            }
            let initial = mailbox.try_snapshot().await.unwrap();
            let fence = store.settlement().control_fence(&a).unwrap();
            let intent = store
                .settlement()
                .request_native_control(fence.clone(), &initial, kind)
                .unwrap();
            commit(&mut store, intent.clone());
            assert!(commit(&mut store, intent).is_none());
            let permit = store.claim_native_control(&fence, &initial).await.unwrap();
            assert!(store.claim_native_control(&fence, &initial).await.is_err());
            let mut host_calls = 0usize;
            let permit = if case == 4 {
                let epoch = store.settlement().epoch();
                drop(store);
                store = open();
                assert_ne!(store.settlement().epoch(), epoch);
                assert!(
                    permit
                        .perform(
                            store.settlement(),
                            &fence,
                            &initial,
                            |_| true,
                            |_, _| panic!()
                        )
                        .is_err()
                );
                let fresh = store.claim_native_control(&fence, &initial).await.unwrap();
                commit(&mut store, planned("before", channel.get() + 5, 4, &old).1);
                assert!(store.claim_native_control(&fence, &initial).await.is_err());
                fresh
            } else {
                permit
            };
            let delayed = if replace {
                crate::services::discord::mailbox_finish_turn(
                    &shared,
                    &ProviderKind::Claude,
                    channel,
                )
                .await;
                let next = Arc::new(CancelToken::new());
                start(&shared, channel, &next).await;
                let changed = mailbox.try_snapshot().await.unwrap();
                assert!(
                    store
                        .settlement()
                        .request_native_control(fence.clone(), &changed, Cancel)
                        .is_err()
                );
                let result = permit.perform(
                    store.settlement(),
                    &fence,
                    &changed,
                    |_| true,
                    |_, _| {
                        host_calls += 1;
                        Ended
                    },
                );
                assert!(result.is_err());
                assert!(!next.cancelled.load(Ordering::Acquire));
                assert!(mailbox_holds(&shared, channel, &next).await);
                assert_eq!(host_calls, 0);
                None
            } else {
                let result = result.unwrap();
                let foreground = case != 6;
                if case == 7 {
                    let plan = planned("in-flight", channel.get() + 5, 4, &old).1;
                    assert!(
                        store
                            .apply(store.settlement().epoch(), plan)
                            .unwrap()
                            .is_some()
                    );
                }
                let event = permit
                    .perform(
                        store.settlement(),
                        &fence,
                        &initial,
                        |_| foreground,
                        |confirmed, op| {
                            assert_eq!(confirmed, &fence);
                            assert_eq!(op, kind);
                            host_calls += 1;
                            result
                        },
                    )
                    .unwrap();
                if case == 7 {
                    assert!(store.wait_commit().unwrap().is_some());
                }
                if case == 4 {
                    commit(&mut store, planned("during", channel.get() + 6, 5, &old).1);
                }
                assert!(commit(&mut store, event.clone()).is_some());
                assert!(commit(&mut store, event.clone()).is_none());
                assert_eq!(store.settlement().native_control_result(&a), Some(result));
                let first_calls = usize::from(foreground && case != 7);
                assert_eq!(host_calls, first_calls);
                if result == Ended {
                    assert!(store.claim_native_control(&fence, &initial).await.is_err());
                    Some(event)
                } else {
                    let retry = store.claim_native_control(&fence, &initial).await.unwrap();
                    assert_eq!(store.settlement().native_control_result(&a), None);
                    let retry = if result == InterruptAccepted {
                        let upgrade = store
                            .settlement()
                            .request_native_control(fence.clone(), &initial, Terminate)
                            .unwrap();
                        assert!(commit(&mut store, upgrade).is_some());
                        assert!(
                            retry
                                .perform(
                                    store.settlement(),
                                    &fence,
                                    &initial,
                                    |_| true,
                                    |_, _| panic!()
                                )
                                .is_err()
                        );
                        store.claim_native_control(&fence, &initial).await.unwrap()
                    } else {
                        retry
                    };
                    assert!(store.apply(store.settlement().epoch(), event).is_err());
                    let success = if foreground { Ended } else { InterruptAccepted };
                    let event = retry
                        .perform(
                            store.settlement(),
                            &fence,
                            &initial,
                            |_| true,
                            |_, op| {
                                assert_eq!(op, if foreground { Terminate } else { Stop });
                                host_calls += 1;
                                success
                            },
                        )
                        .unwrap();
                    assert_eq!(host_calls, first_calls + 1);
                    assert!(commit(&mut store, event.clone()).is_some());
                    assert_eq!(store.settlement().native_control_result(&a), Some(success));
                    Some(event)
                }
            };
            if let Some(event) = delayed {
                crate::services::discord::mailbox_finish_turn(
                    &shared,
                    &ProviderKind::Claude,
                    channel,
                )
                .await;
                let next = Arc::new(CancelToken::new());
                start(&shared, channel, &next).await;
                let (b, plan) = planned("b", channel.get() + 1, 2, &next);
                commit(&mut store, plan);
                commit(
                    &mut store,
                    SettlementEvent::Attempt {
                        attempt: b.clone(),
                        command: Command::MarkKeyed,
                    },
                );
                assert!(commit(&mut store, event).is_none());
                assert!(matches!(
                    store.settlement().attempt(&b).unwrap().phase,
                    AttemptPhase::Keyed { .. }
                ));
                assert!(!next.cancelled.load(Ordering::Acquire));
            }
            assert!(matches!(
                store.settlement().attempt(&waiting).unwrap().phase,
                AttemptPhase::Planned { .. }
            ));
            assert!(
                store
                    .settlement()
                    .attempt(&a)
                    .unwrap()
                    .phase
                    .outcome()
                    .is_none()
            );
        }
    });
}

#[test]
fn durable_native_controls_upgrade_and_retire_without_freezing_admission() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    std::fs::create_dir_all(runtime.path().join("runtime")).unwrap();
    let root =
        adk_runtime::services::dcserver_singleton::acquire_for_tests(runtime.path()).unwrap();
    run(async {
        for (case, initial, upgrade, result) in [
            (0, Stop, None, Some(InterruptAccepted)),
            (1, Stop, None, Some(Unconfirmed)),
            (2, Cancel, None, None),
            (3, Cancel, Some(Stop), Some(InterruptAccepted)),
            (4, Cancel, Some(Terminate), Some(Ended)),
        ] {
            let channel = ChannelId::new(5_340_651_000 + case * 10);
            let open = || {
                ChannelStore::open(
                    &root,
                    runtime.path(),
                    "claude",
                    channel.get(),
                    Budget {
                        passive: 0,
                        ..Budget::default()
                    },
                )
                .unwrap()
            };
            let shared = discord::make_shared_data_for_tests();
            let actor = Arc::new(CancelToken::new());
            start(&shared, channel, &actor).await;
            let current = shared.mailbox(channel).try_snapshot().await.unwrap();
            let mut store = open();
            let path = store
                .runtime_base()
                .join(format!("runtime/native-settlement/claude/{channel}.json"));
            let snapshot = || {
                serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap()).unwrap()
            };
            let (attempt, plan) = planned("retiring", channel.get() + 1, 1, &actor);
            commit(&mut store, plan);
            let apply = |store: &mut ChannelStore, command| {
                assert!(
                    commit(
                        store,
                        SettlementEvent::Attempt {
                            attempt: attempt.clone(),
                            command
                        }
                    )
                    .is_some()
                );
            };
            apply(
                &mut store,
                Command::BindSource(SourceHandle {
                    owner: channel.get(),
                    source: SourceId {
                        path: "test-projection".into(),
                        ino: 1,
                    },
                    generation: 1,
                    range: [0, 10],
                    ordinal: 1,
                }),
            );
            apply(&mut store, Command::MarkKeyed);
            let fence = store.settlement().control_fence(&attempt).unwrap();
            let request = |store: &ChannelStore, kind| {
                store
                    .settlement()
                    .request_native_control(fence.clone(), &current, kind)
                    .unwrap()
            };
            let intent = request(&store, initial);
            assert!(commit(&mut store, intent).is_some());
            if initial == Cancel {
                assert!(store.claim_native_control(&fence, &current).await.is_err());
            }
            if let Some(upgrade) = upgrade {
                let intent = request(&store, upgrade);
                assert!(commit(&mut store, intent).is_some());
                let downgrade = request(&store, Cancel);
                assert!(matches!(
                    store.apply(store.settlement().epoch(), downgrade),
                    Err(StoreError::Refused(Refusal::ForeignSource))
                ));
            }
            let mut superseded = None;
            if let Some(result) = result {
                let permit = store.claim_native_control(&fence, &current).await.unwrap();
                let event = permit
                    .perform(
                        store.settlement(),
                        &fence,
                        &current,
                        |_| true,
                        |_, kind| {
                            assert_eq!(kind, upgrade.unwrap_or(initial));
                            result
                        },
                    )
                    .unwrap();
                assert!(commit(&mut store, event.clone()).is_some());
                assert_eq!(
                    store.settlement().native_control_result(&attempt),
                    Some(result)
                );
                if result == Unconfirmed {
                    drop(store.claim_native_control(&fence, &current).await.unwrap());
                    superseded = Some(event);
                }
            }
            assert!(matches!(
                store.apply(
                    store.settlement().epoch(),
                    SettlementEvent::CloseSource { ordinal: 1 }
                ),
                Err(StoreError::Refused(Refusal::SourceLive))
            ));
            apply(
                &mut store,
                Command::CommitControl(Control::Cancelled { row: None }),
            );
            apply(&mut store, Command::AckCleanup);
            if let Some(event) = superseded {
                assert!(matches!(
                    store.apply(store.settlement().epoch(), event),
                    Err(StoreError::Refused(Refusal::ForeignSource))
                ));
            }
            assert_eq!(
                snapshot()["state"]["controls"]["active"]
                    .as_array()
                    .unwrap()
                    .len(),
                1
            );
            apply(&mut store, Command::Retire);
            assert!(matches!(
                store.settlement().attempt(&attempt).unwrap().phase,
                AttemptPhase::Retired { .. }
            ));
            assert!(snapshot()["state"].get("controls").is_none());
            assert!(commit(&mut store, SettlementEvent::CloseSource { ordinal: 1 }).is_some());
            assert!(store.settlement().attempt(&attempt).is_none());
            let epoch = store.settlement().epoch();
            drop(store);

            let mut reopened = open();
            assert!(reopened.settlement().epoch() > epoch);
            assert!(snapshot()["state"].get("migration_drain").is_none());
            assert!(snapshot()["state"].get("controls").is_none());
            assert!(reopened.settlement().attempt(&attempt).is_none());
            let (_, replay) = planned("replayed", channel.get() + 1, 2, &actor);
            assert!(matches!(
                reopened.apply(reopened.settlement().epoch(), replay),
                Err(StoreError::Refused(Refusal::BelowFloor))
            ));
            let (_, plan) = planned("next", channel.get() + 2, 2, &actor);
            assert!(commit(&mut reopened, plan).is_some());
        }
    });
}
