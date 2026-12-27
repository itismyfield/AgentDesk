use crate::services::discord::health::test_support::queued_for_process;
use std::sync::Arc;

use poise::serenity_prelude::{self as serenity, ChannelId, MessageId, UserId};

use super::super::clear_persist_failure_tests::seed_session;
use super::super::{ClearReport, clear_channel_session_state};
use crate::services::discord::{SharedData, make_shared_data_for_tests};
use crate::services::provider::{CancelToken, ProviderKind};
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

    let clear = clear_channel_session_state(&http, shared, &PROVIDER, channel, "/clear");
    clear.await.expect("a clear always commits")
}

fn count_line(report: &ClearReport) -> String {
    report.reply().lines().nth(1).unwrap_or_default().to_owned()
}

#[tokio::test]
async fn clear_reply_counts_each_waiting_source_once() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = make_shared_data_for_tests();
    let channel = ChannelId::new(1_479_671_305_176_000_000);
    seed_session(&shared, channel).await;
    let id = |n: u64| MessageId::new(channel.get() + n);
    let start = crate::services::discord::mailbox_try_start_turn;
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

    assert_eq!(count_line(&report), "대기 메시지 5건을 비웠어요.");
    let report = report.excluding(id(9));
    assert_eq!(
        count_line(&report),
        "대기 메시지 4건을 비웠어요.",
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
            .contains(crate::services::discord::commands::SESSION_CLEARED_RESPONSE)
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
async fn clear_reply_leaves_retained_inputs_out_of_the_waiting_count() {
    use crate::services::turn_orchestrator::native_settlement::{
        ChannelSettlement, ClearAck, ClearEvent, ClearFence, ClearTargets, SelectorExpectation,
        SettlementEvent,
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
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
            let counted = reply.contains("대기 메시지 1건을 비웠어요.");
            assert_eq!(counted, waiting == 1, "{route}, waiting={waiting}: {reply}");
            assert_eq!(
                reply.contains("대기 메시지"),
                waiting == 1,
                "{route}: {reply}"
            );
        }
    }
}
