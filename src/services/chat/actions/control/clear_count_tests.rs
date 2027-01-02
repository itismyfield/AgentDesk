use crate::services::chat::status::test_support::queued_for_process;
use std::sync::Arc;

use crate::domain::ids::{ChannelId, MessageId, UserId};
use poise::serenity_prelude as serenity;

use super::super::clear_persist_failure_tests::seed_session;
use super::super::{ClearReport, clear_channel_session_state};
use crate::domain::provider::ProviderKind;
use crate::services::chat::SharedData;
use crate::services::chat::discord_fixture::make_shared_data_for_tests;
use crate::services::provider::CancelToken;
use crate::services::turn_orchestrator::{Intervention, QueuePersistenceContext};

use crate::services::turn_orchestrator::test_support::admit_v2_fixture;

const PROVIDER: ProviderKind = ProviderKind::Claude;

fn input(id: MessageId, sources: &[MessageId]) -> Intervention {
    Intervention {
        source_message_ids: sources.to_vec(),
        text: format!("waiting before the clear {id}"),
        ..queued_for_process(id.get())
    }
}

async fn clear(shared: &Arc<SharedData>, channel: ChannelId) -> ClearReport {
    let http = Arc::new(serenity::Http::new(""));

    let clear = clear_channel_session_state(
        crate::services::chat::outbound::channel::turn_io(&http),
        shared,
        &PROVIDER,
        channel,
        "/clear",
    );
    clear.await.expect("a clear always commits")
}

fn count_line(report: &ClearReport) -> String {
    report.reply().lines().nth(1).unwrap_or_default().to_owned()
}

#[tokio::test]
async fn clear_reply_counts_each_waiting_source_once() {
    let shared = make_shared_data_for_tests();
    let channel = ChannelId::new(1_479_671_305_176_000_000);
    seed_session(&shared, channel).await;
    let id = |n: u64| MessageId::new(channel.get() + n);
    let start = crate::services::chat::mailbox_try_start_turn;
    assert!(
        start(
            &shared,
            channel,
            Arc::new(CancelToken::new()),
            UserId::new(1),
            id(1)
        )
        .await
    );
    let persistence = QueuePersistenceContext::new(&PROVIDER, &shared.token_hash, None);
    let merged = input(id(2), &[id(2), id(3), id(4)]);
    let command = input(id(9), &[id(9)]);
    let mailbox = shared.mailbox(channel);
    let last = input(id(5), &[id(5)]);
    for item in [merged, last, command] {
        admit_v2_fixture(&mailbox, channel, item, &persistence)
            .await
            .unwrap();
    }

    let report = clear(&shared, channel).await;

    assert_eq!(count_line(&report), "대기 중인 글 5개를 비웠어요.");
    let report = report.excluding(id(9));
    assert_eq!(
        count_line(&report),
        "대기 중인 글 4개를 비웠어요.",
        "the clear command itself was never waiting"
    );
    let ids = report
        .discarded
        .unwrap()
        .into_iter()
        .map(|id| id.get())
        .collect();
    use crate::services::turn_orchestrator::native_settlement::{
        AttemptId, AttemptPhase, ChannelSettlement, ClearAck, ClearEvent, ClearFence,
        ClearHostResult, ClearTargets, Command, Frame, FrameHash, Receipt, ReceiptKind, Refusal,
        SelectorExpectation, SelectorResult, SettlementEvent, SourceHandle, SourceId, Ticket,
    };
    let mut owner = ChannelSettlement::new(channel.get(), 1, Default::default());
    let confirm = |owner: &mut ChannelSettlement, candidate| {
        let revision = owner.apply(owner.epoch(), candidate).unwrap().unwrap();
        assert!(owner.commit_ack(revision));
    };
    let attempt = |key: &str| AttemptId {
        namespace: "claude".into(),
        key: key.into(),
    };
    let plan = |key, n| SettlementEvent::Plan {
        attempt: attempt(key),
        ticket: Ticket {
            input: id(n).get(),
            generation: 1,
        },
        frame: Frame {
            hash: FrameHash::LegacyBlake3(42),
            offset: 0,
        },
        attribution: None,
    };
    let source = SourceId {
        path: "same-frame".into(),
        ino: 1,
    };
    let bind = Command::BindSource(SourceHandle {
        owner: channel.get(),
        source: source.clone(),
        generation: 1,
        range: [0, 2],
        ordinal: 1,
    });
    confirm(&mut owner, plan("planned", 2));
    confirm(&mut owner, plan("bound", 4));
    confirm(
        &mut owner,
        SettlementEvent::Attempt {
            attempt: attempt("bound"),
            command: bind.clone(),
        },
    );
    let target = ClearTargets {
        originals: ids,
        reservations: [attempt("planned"), attempt("bound")].into(),
        ..Default::default()
    };
    let fence = ClearFence {
        queue: None,
        host: None,
        request: uuid::Uuid::new_v4(),
        epoch: 1,
        revision: owner.revision(),
        episode: None,
        targets: target.clone(),
        selector: SelectorExpectation::VerifiedAbsent,
    };
    let candidate = SettlementEvent::Clear(ClearEvent::Fence(Box::new(fence)));
    let first = owner.apply(1, candidate.clone()).unwrap().unwrap();
    assert!(owner.clear_permit().is_none());
    assert!(owner.commit_failed(first));
    confirm(&mut owner, candidate);
    let permit = owner.clear_permit().unwrap();
    let unconfirmed = ClearReport::from_native(owner.clear_fence().unwrap());
    assert_eq!(unconfirmed.discarded_count(), None);
    assert!(!unconfirmed.confirmed());
    assert!(
        !unconfirmed
            .reply()
            .contains(crate::services::chat::actions::SESSION_CLEARED_RESPONSE)
    );
    assert!(
        owner
            .apply(
                1,
                SettlementEvent::Clear(ClearEvent::Ack(
                    permit,
                    ClearAck::Removed(ClearTargets::default())
                ))
            )
            .is_err()
    );
    let removed = SettlementEvent::Clear(ClearEvent::Ack(permit, ClearAck::Removed(target)));
    confirm(&mut owner, removed.clone());
    assert_eq!(owner.apply(1, removed), Ok(None));
    for key in ["planned", "bound"] {
        assert!(matches!(
            owner.attempt(&attempt(key)).unwrap().phase,
            AttemptPhase::Abandoned { .. }
        ));
    }
    let awaiting_host = ClearReport::from_native(owner.clear_fence().unwrap());
    assert_eq!(awaiting_host.discarded_count(), Some(4));
    assert!(
        !awaiting_host.confirmed(),
        "the removal count is not a host ACK"
    );
    confirm(
        &mut owner,
        SettlementEvent::Clear(ClearEvent::Ack(
            permit,
            ClearAck::Selector(SelectorResult::VerifiedAbsent),
        )),
    );
    assert!(!ClearReport::from_native(owner.clear_fence().unwrap()).confirmed());
    confirm(
        &mut owner,
        SettlementEvent::Clear(ClearEvent::Ack(
            permit,
            ClearAck::Host(ClearHostResult::VerifiedAbsent),
        )),
    );
    assert!(ClearReport::from_native(owner.clear_fence().unwrap()).confirmed());
    confirm(&mut owner, plan("new", 10));
    for command in [
        bind,
        Command::MarkKeyed,
        Command::RecordReceipt(Receipt {
            source,
            generation: 1,
            kind: ReceiptKind::User,
            row: 0,
            end: 1,
        }),
    ] {
        confirm(
            &mut owner,
            SettlementEvent::Attempt {
                attempt: attempt("new"),
                command,
            },
        );
    }
    assert!(matches!(
        owner.attempt(&attempt("new")).unwrap().phase,
        AttemptPhase::Receipted { .. }
    ));
    let second = ClearFence {
        queue: None,
        host: None,
        request: uuid::Uuid::new_v4(),
        epoch: 1,
        revision: owner.revision(),
        episode: None,
        targets: ClearTargets::default(),
        selector: SelectorExpectation::VerifiedAbsent,
    };
    confirm(
        &mut owner,
        SettlementEvent::Clear(ClearEvent::Fence(Box::new(second))),
    );
    let permit = owner.clear_permit().unwrap();
    for ack in [
        ClearAck::Removed(ClearTargets::default()),
        ClearAck::Selector(SelectorResult::VerifiedAbsent),
        ClearAck::Host(ClearHostResult::VerifiedAbsent),
    ] {
        confirm(
            &mut owner,
            SettlementEvent::Clear(ClearEvent::Ack(permit, ack)),
        );
    }
    assert!(owner.clear_fence().unwrap().confirmed());
    for n in 2..=5 {
        assert_eq!(owner.apply(1, plan("stale", n)), Err(Refusal::BelowFloor));
    }
}

#[tokio::test]
async fn clear_reply_never_counts_the_running_turns_absorbed_source() {
    let shared = make_shared_data_for_tests();
    for (n, waiting) in [(0u64, 0usize), (1, 1)] {
        let channel = ChannelId::new(1_479_671_305_259_000_000 + n);
        seed_session(&shared, channel).await;
        let id = |k: u64| MessageId::new(channel.get() + 10 + k);
        let mailbox = shared.mailbox(channel);
        let persistence = QueuePersistenceContext::new(&PROVIDER, &shared.token_hash, None);
        admit_v2_fixture(
            &mailbox,
            channel,
            input(id(1), &[id(1), id(2)]),
            &persistence,
        )
        .await
        .unwrap();
        let front = mailbox
            .v2_request(|slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                let front = owner.front().ok_or("no front")?;
                assert!(owner.grant_front(&front)?);
                owner
                    .claim_turn(front.1.message_id, &front)
                    .ok_or("front claim lost".into())
            })
            .await
            .unwrap();
        let token = Arc::new(CancelToken::new());
        assert!(
            mailbox
                .try_start_owner_front((token, UserId::new(7)), front, persistence.clone())
                .await
                .started
        );
        if waiting == 1 {
            let later = Intervention {
                author_id: UserId::new(8),
                ..input(id(3), &[id(3)])
            };
            admit_v2_fixture(&mailbox, channel, later, &persistence)
                .await
                .unwrap();
        }

        let report = clear(&shared, channel).await;

        let reply = report.reply();
        let counted = reply.contains("대기 중인 글 1개를 비웠어요.");
        assert_eq!(counted, waiting == 1, "waiting={waiting}: {reply}");
        assert_eq!(reply.contains("대기 중인 글"), waiting == 1, "{reply}");
    }
}

#[tokio::test]
async fn clear_reply_leaves_retained_inputs_out_of_the_waiting_count() {
    use crate::services::turn_orchestrator::native_settlement::{
        ChannelSettlement, ClearAck, ClearEvent, ClearFence, ClearTargets, SelectorExpectation,
        SettlementEvent,
    };
    let shared = make_shared_data_for_tests();
    let persistence = QueuePersistenceContext::new(&PROVIDER, &shared.token_hash, None);
    for (n, waiting) in [(0u64, 0u64), (1, 1)] {
        let channel = ChannelId::new(1_479_671_305_340_000_000 + n);
        seed_session(&shared, channel).await;
        let id = |k: u64| channel.get() + 10 + k;
        let item = |k: u64| {
            serde_json::json!({"author_id":7,"message_id":id(k),"channel_id":channel.get(),
                "queued_generation":5,"source_message_ids":[id(k)],"text":format!("input {k}")})
        };
        let retained = |k: u64| {
            serde_json::json!({"input":{"identity":{"primary":id(k),"queued_generation":5,
                    "sources":[{"message_id":id(k),"queued_generation":5}]},
                "original":item(k),"phase":"unknown","attempt":null,"payload":null,
                "confirmation_deadline_ms":null},"disposition":"opaque_unsent",
                "reason":{"kind":"unconfirmed"},"notice":{"kind":"unconfirmed","enqueued":false}})
        };
        let snapshot = serde_json::json!({"version":2,"head_injection":null,
            "items":(0..waiting).map(|k| item(9 + k)).collect::<Vec<_>>(),
            "retained_inputs":[retained(1), retained(2), retained(3)],
            "terminal_identities":[]});
        let (path, namespace) =
            crate::services::turn_orchestrator::v2_queue(&persistence, channel).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_vec(&snapshot).unwrap()).unwrap();
        let mailbox = shared.mailbox(channel);
        mailbox.v2_adopt(path.clone(), namespace).await.unwrap();

        let context = persistence.clone();
        let (queue, settled) = mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("no V2 owner")?;
                owner.capture_native_clear(&context, channel, |_| true)
            })
            .await
            .unwrap();
        let mut settlement = ChannelSettlement::new(channel.get(), 1, Default::default());
        let targets = ClearTargets {
            originals: queue.originals(),
            settled,
            markers: queue.markers(),
            ..Default::default()
        };
        let fence = ClearFence {
            request: uuid::Uuid::new_v4(),
            epoch: settlement.epoch(),
            revision: settlement.revision(),
            episode: None,
            targets: targets.clone(),
            selector: SelectorExpectation::VerifiedAbsent,
            queue: Some(queue),
            host: None,
        };
        assert_eq!(targets.originals.len() as u64, 3 + waiting);
        let mut confirm = |event| {
            let revision = settlement.apply(1, event).unwrap().unwrap();
            assert!(settlement.commit_ack(revision));
            settlement.clear_permit().unwrap()
        };
        let permit = confirm(SettlementEvent::Clear(ClearEvent::Fence(Box::new(fence))));
        confirm(SettlementEvent::Clear(ClearEvent::Ack(
            permit,
            ClearAck::Removed(targets),
        )));
        let native = ClearReport::from_native(settlement.clear_fence().unwrap());
        let mailbox_clear = clear(&shared, channel).await;

        let after: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(after["items"], serde_json::json!([]));
        assert_eq!(after["retained_inputs"], serde_json::json!([]));
        for (route, report) in [("native", native), ("mailbox", mailbox_clear)] {
            let reply = report.reply();
            let counted = reply.contains("대기 중인 글 1개를 비웠어요.");
            assert_eq!(counted, waiting == 1, "{route}, waiting={waiting}: {reply}");
            assert_eq!(
                reply.contains("대기 중인 글"),
                waiting == 1,
                "{route}: {reply}"
            );
        }
    }
}

#[test]
fn clear_fence_rejects_live_no_key_transitions_on_reserved_inputs() {
    use crate::services::turn_orchestrator::native_settlement::{
        AttemptId, AttemptPhase, ChannelSettlement, ClearAck, ClearEvent, ClearFence, ClearTargets,
        Command, Frame, FrameHash, Refusal, SelectorExpectation, SettlementEvent, SourceHandle,
        SourceId, Ticket,
    };

    let mut owner = ChannelSettlement::new(71, 1, Default::default());
    let apply = |owner: &mut ChannelSettlement, event| {
        let revision = owner.apply(owner.epoch(), event).unwrap().unwrap();
        assert!(owner.commit_ack(revision));
    };
    let attempt = |key: &str| AttemptId {
        namespace: "claude/test".into(),
        key: key.into(),
    };
    let command = |attempt, command| SettlementEvent::Attempt { attempt, command };
    let planned = attempt("planned");
    let bound = attempt("bound");
    for (attempt, input) in [(planned.clone(), 2), (bound.clone(), 3)] {
        apply(
            &mut owner,
            SettlementEvent::Plan {
                attempt,
                ticket: Ticket {
                    input,
                    generation: 1,
                },
                frame: Frame {
                    hash: FrameHash::Sha256([0; 32]),
                    offset: 0,
                },
                attribution: None,
            },
        );
    }
    apply(
        &mut owner,
        command(
            bound.clone(),
            Command::BindSource(SourceHandle {
                owner: 71,
                source: SourceId {
                    path: "fixture".into(),
                    ino: 1,
                },
                generation: 1,
                range: [0, 2],
                ordinal: 1,
            }),
        ),
    );
    let targets = ClearTargets {
        originals: [2, 3].into(),
        reservations: [planned.clone(), bound.clone()].into(),
        ..Default::default()
    };
    let fence = ClearFence {
        request: uuid::Uuid::new_v4(),
        epoch: owner.epoch(),
        revision: owner.revision(),
        episode: None,
        targets: targets.clone(),
        selector: SelectorExpectation::VerifiedAbsent,
        queue: None,
        host: None,
    };
    apply(
        &mut owner,
        SettlementEvent::Clear(ClearEvent::Fence(Box::new(fence))),
    );
    for id in [&planned, &bound] {
        for step in [Command::MarkNotSent, Command::MarkAbandoned] {
            assert_eq!(
                owner.apply(1, command(id.clone(), step)),
                Err(Refusal::ControlMismatch)
            );
        }
    }
    let permit = owner.clear_permit().unwrap();
    apply(
        &mut owner,
        SettlementEvent::Clear(ClearEvent::Ack(permit, ClearAck::Removed(targets))),
    );
    for id in [&planned, &bound] {
        assert!(matches!(
            owner.attempt(id).unwrap().phase,
            AttemptPhase::Abandoned { .. }
        ));
    }
}

#[test]
fn clear_holds_retired_owner_and_removed_reservation_until_confirmation() {
    use crate::services::turn_orchestrator::native_settlement as settlement;
    use settlement::{
        AttemptId, AttemptPhase, Attribution, Budget, ChannelSettlement, ClearAck, ClearEpisode,
        ClearEvent, ClearFence, ClearHostResult, ClearTargets, Command, Disposition, Frame,
        FrameHash, Outcome, SelectorExpectation, SelectorResult, SettlementEvent, Ticket,
    };

    let mut owner = ChannelSettlement::new(
        71,
        1,
        Budget {
            passive: 0,
            ..Default::default()
        },
    );
    let apply = |owner: &mut ChannelSettlement, event| {
        let revision = owner.apply(owner.epoch(), event).unwrap().unwrap();
        assert!(owner.commit_ack(revision));
    };
    let primary = AttemptId {
        namespace: "claude/test".into(),
        key: "primary".into(),
    };
    let reserved = AttemptId {
        namespace: "claude/test".into(),
        key: "reserved".into(),
    };
    let unrelated = AttemptId {
        namespace: "claude/test".into(),
        key: "unrelated".into(),
    };
    let attribution: Attribution = serde_json::from_value(serde_json::json!({
        "key": {
            "identity": {"primary": 1, "queued_generation": 1,
                "sources": [{"message_id": 1, "queued_generation": 1}]},
            "attempt": {"nonce": "primary", "provider": "claude",
                "target": {"host": "herdr_core", "owner": "pane", "root": "/fixture", "execution_nonce": "run"},
                "source": {"kind": "pre_source"}}
        },
        "owning_episode": {"user_message_id": 1, "turn_nonce": "turn", "generation": 1}
    })).unwrap();
    let episode = ClearEpisode {
        attempt: primary.clone(),
        episode: attribution.owning_episode.clone().unwrap(),
        target: attribution.key.attempt.target.clone(),
    };
    let command = |attempt: &AttemptId, command| SettlementEvent::Attempt {
        attempt: attempt.clone(),
        command,
    };
    for (attempt, input, attribution) in [
        (primary.clone(), 1, Some(Box::new(attribution))),
        (reserved.clone(), 2, None),
        (unrelated.clone(), 3, None),
    ] {
        apply(
            &mut owner,
            SettlementEvent::Plan {
                attempt,
                ticket: Ticket {
                    input,
                    generation: 1,
                },
                frame: Frame {
                    hash: FrameHash::Sha256([0; 32]),
                    offset: 0,
                },
                attribution,
            },
        );
    }
    apply(&mut owner, command(&primary, Command::MarkKeyed));
    let targets = ClearTargets {
        originals: [2].into(),
        reservations: [reserved.clone()].into(),
        ..Default::default()
    };
    let fence = ClearFence {
        request: uuid::Uuid::new_v4(),
        epoch: owner.epoch(),
        revision: owner.revision(),
        episode: Some(episode.clone()),
        targets: targets.clone(),
        selector: SelectorExpectation::VerifiedAbsent,
        queue: None,
        host: None,
    };
    apply(
        &mut owner,
        SettlementEvent::Clear(ClearEvent::Fence(Box::new(fence))),
    );
    let permit = owner.clear_permit().unwrap();
    let ack = |result| SettlementEvent::Clear(ClearEvent::Ack(permit, result));

    for step in [
        Command::CommitOutcome(Outcome {
            disposition: Disposition::Transferred,
            range: None,
        }),
        Command::AckCleanup,
        Command::Retire,
    ] {
        apply(&mut owner, command(&primary, step));
    }
    assert!(matches!(
        owner.attempt(&primary).unwrap().phase,
        AttemptPhase::Retired { .. }
    ));
    assert!(owner.clear_removal_ready());
    apply(&mut owner, command(&unrelated, Command::MarkNotSent));
    assert!(owner.attempt(&unrelated).is_none());

    apply(&mut owner, ack(ClearAck::Removed(targets.clone())));
    assert!(matches!(
        owner.attempt(&reserved).unwrap().phase,
        AttemptPhase::Abandoned { .. }
    ));
    assert_eq!(owner.apply(1, ack(ClearAck::Removed(targets))), Ok(None));
    apply(
        &mut owner,
        ack(ClearAck::Selector(SelectorResult::VerifiedAbsent)),
    );
    assert_eq!(
        owner.clear_fence().unwrap().selector_result(),
        Some(SelectorResult::VerifiedAbsent)
    );
    assert!(!owner.clear_fence().unwrap().confirmed());
    apply(
        &mut owner,
        ack(ClearAck::Host(ClearHostResult::Ended(Box::new(episode)))),
    );
    assert!(owner.clear_fence().unwrap().confirmed());
    assert!(owner.attempt(&primary).is_none());
    assert!(owner.attempt(&reserved).is_none());
}

#[cfg(unix)]
async fn actual_user_default_clear_waiting(retired: bool) {
    use crate::config::session_hosts;
    const CHANNEL: u64 = 98_701;
    let source = MessageId::new(CHANNEL + 1);
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedExecution, HostedOwner, HostedState, SourceRef,
    };
    use crate::db::test_postgres_db::TestPostgresDb;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _boot = session_hosts::force_for_test(Some("node"), &[(CHANNEL, "node")]);
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
        Some(pool.clone()),
    );
    let channel = ChannelId::new(CHANNEL);
    let provider = ProviderKind::Claude;
    seed_session(&shared, channel).await;
    let logical = crate::services::chat::adk_session::build_adk_session_key(
        &shared, channel, &provider, None,
    )
    .await
    .unwrap();
    if retired {
        let owner = HostedOwner {
            provider: "claude".into(),
            discord_token_hash: shared.token_hash.clone(),
            channel_id: CHANNEL.to_string(),
            logical_key: logical.clone(),
            owner_node: "node".into(),
            runtime_root: "/fixture/runtime".into(),
        };
        let mut hosted = HostedExecution::pending(
            owner.clone(),
            "retired-clear-fixture".into(),
            SourceRef {
                runtime_root: owner.runtime_root.clone(),
                channel: owner.channel_id.clone(),
                provider: owner.provider.clone(),
                logical_key: logical.clone(),
                execution_nonce: "retired-clear-fixture".into(),
                initial_source: None,
                baseline_event_seq: None,
            },
        );
        hosted.state = HostedState::Retired;
        sqlx::query("INSERT INTO sessions (session_key,provider,status,identity_kind,discord_token_hash,channel_id,hosted_execution) VALUES ($1,'claude','idle','discord_channel',$2,$3,$4)")
            .bind(&logical).bind(&shared.token_hash).bind(CHANNEL.to_string()).bind(serde_json::to_value(hosted).unwrap())
            .execute(&pool).await.unwrap();
    }
    let persistence = QueuePersistenceContext::new(&provider, &shared.token_hash, None);
    admit_v2_fixture(
        &shared.mailbox(channel),
        channel,
        input(source, &[source]),
        &persistence,
    )
    .await
    .unwrap();
    let http = std::sync::Arc::new(poise::serenity_prelude::Http::new(""));
    let report = super::super::clear_channel_session_state(
        crate::services::chat::outbound::channel::turn_io(&http),
        &shared,
        &provider,
        channel,
        "/clear",
    )
    .await
    .unwrap();
    assert_eq!(
        report.execution.is_some(),
        retired,
        "actual_clear_expected_public_branch_contract"
    );
    assert_eq!(report.discarded_count(), Some(1));
    assert!(
        shared
            .mailbox(channel)
            .snapshot()
            .await
            .v2_queue
            .is_some_and(|(depth, _)| depth == 0)
    );
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn user_default_actual_general_clear_discards_waiting_pg() {
    for retired in [false, true] {
        actual_user_default_clear_waiting(retired).await;
    }
}

fn command_data(shared: Arc<SharedData>) -> crate::services::chat::Data {
    crate::services::chat::Data {
        shared,
        token: "test-token".into(),
        provider: PROVIDER,
    }
}

#[tokio::test]
async fn waiting_inputs_cancel_by_request_without_a_slash_command() {
    use crate::services::chat::actions::waiting_owner::cancel_waiting;
    let shared = make_shared_data_for_tests();
    let channel = ChannelId::new(1_479_671_305_177_000_000);
    seed_session(&shared, channel).await;
    let id = |n: u64| MessageId::new(channel.get() + n);
    let token = Arc::new(CancelToken::new());
    let start = crate::services::chat::mailbox_try_start_turn;
    assert!(start(&shared, channel, token, UserId::new(1), id(1)).await);
    let persistence = QueuePersistenceContext::new(&PROVIDER, &shared.token_hash, None);
    let mailbox = shared.mailbox(channel);
    for n in [2, 3] {
        admit_v2_fixture(&mailbox, channel, input(id(n), &[id(n)]), &persistence)
            .await
            .unwrap();
    }
    let data = command_data(shared);
    let request = id(9).get();
    let cancel = |target| cancel_waiting(&data, (request, channel), target);

    assert_eq!(cancel(Some(id(2))).await, "대기 중인 글을 취소했어요.");
    assert!(cancel(Some(id(2))).await.starts_with("이미 처리했거나"));
    let all = cancel(None).await;
    assert!(all.starts_with("대기 중인 글 1개와 보관 0개"), "{all}");
    assert!(all.contains(&format!("waiting before the clear {}", id(3))));
}

#[tokio::test]
async fn public_access_answers_only_the_owner_without_a_slash_command() {
    use crate::services::chat::actions::provider_settings::public_access;
    let data = command_data(make_shared_data_for_tests());
    let (channel, owner, other) = (ChannelId::new(7), UserId::new(42), UserId::new(43));
    {
        let mut settings = data.shared.settings.write().await;
        settings.owner_user_id = Some(owner.get());
        settings.allow_all_users = true;
    }
    let refused = public_access(&data, (1, channel, other), Some(false)).await;
    assert!(refused.contains("소유자만 바꿀 수"), "{refused}");
    let shown = public_access(&data, (2, channel, owner), None).await;
    assert!(shown.starts_with("공개 접근이 켜져"), "{shown}");
    assert!(data.shared.settings.read().await.allow_all_users);
}
