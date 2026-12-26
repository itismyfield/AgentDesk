use super::*;
use crate::config::TestRuntimeRootGuard;

fn original(channel: u64, n: u64) -> PendingQueueItem {
    let mut item = super::original(channel, n);
    item.merge_consecutive = true;
    item
}

async fn merged_owner(registry: &ChannelMailboxRegistry, channel: u64) -> ChannelMailboxHandle {
    let mailbox = owner(registry, channel, 0).await;
    for n in 0..2 {
        arrive(&mailbox, channel, n).await;
    }
    mailbox
}

async fn claim(mailbox: &ChannelMailboxHandle) -> FrontClaim {
    let front = mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().ok_or("owner missing")?;
            let front = owner.front().ok_or("front missing")?;
            owner.grant_front(&front)?;
            Ok(front)
        })
        .await
        .unwrap();
    claim_turn(mailbox, front.1.message_id, &front)
        .await
        .unwrap()
        .unwrap()
}

async fn arrive(mailbox: &ChannelMailboxHandle, channel: u64, n: u64) {
    assert!(matches!(
        admit(mailbox, &original(channel, n), AdmissionTicket::new()).await,
        super::super::super::admission::Admission::Accepted(_)
    ));
}

async fn submit_claim(
    mailbox: &ChannelMailboxHandle,
    channel: u64,
    claim: FrontClaim,
) -> Result<Completion, Failure> {
    let text = std::iter::once(&claim.front().1)
        .chain(claim.followers())
        .map(|item| item.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let expected = text.clone();
    let leaf: Leaf = Box::new(move |frame| {
        assert_eq!(
            frame, expected,
            "the frame must contain only claimed originals"
        );
        Ok(Completion::Submitted)
    });
    pump::submit_front(
        mailbox,
        Some(claim),
        prepared(channel, &text),
        Arc::new(|| 10_000),
        leaf,
    )
    .await
}

#[tokio::test]
async fn claim_followers_are_fixed_after_same_author_arrival() {
    let _root = TestRuntimeRootGuard::new();
    let registry = ChannelMailboxRegistry::default();
    let channel = 7_272_781;
    let mailbox = merged_owner(&registry, channel).await;
    let claim = claim(&mailbox).await;
    assert_eq!(
        claim.followers().len(),
        1,
        "the fixture must claim a merged unit"
    );
    let expected = original(channel, 1).message_id;
    assert_eq!(claim.followers()[0].message_id, expected);
    arrive(&mailbox, channel, 2).await;
    let followers = mailbox
        .v2_request(|slot| {
            Ok(slot
                .as_ref()
                .ok_or("owner missing")?
                .followers()
                .into_iter()
                .map(|item| item.message_id)
                .collect::<Vec<_>>())
        })
        .await
        .unwrap();
    assert_eq!(
        followers,
        [expected],
        "arrival cannot enlarge the claimed unit"
    );
    assert_eq!(
        submit_claim(&mailbox, channel, claim).await,
        Ok(Completion::Submitted)
    );
    let after = snapshot(&mailbox).await;
    assert_eq!(after["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        after["items"][0]["message_id"],
        original(channel, 2).message_id
    );
    assert_eq!(after["terminal_identities"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn cancelling_a_late_arrival_preserves_the_claimed_unit() {
    let _root = TestRuntimeRootGuard::new();
    let registry = ChannelMailboxRegistry::default();
    let channel = 7_272_783;
    let mailbox = merged_owner(&registry, channel).await;
    let claim = claim(&mailbox).await;
    arrive(&mailbox, channel, 2).await;
    let persistence = crate::services::turn_orchestrator::QueuePersistenceContext::new(
        &crate::services::provider::ProviderKind::Claude,
        "drive",
        None,
    );
    let removed = mailbox
        .cancel_queued_primary_message(
            poise::serenity_prelude::MessageId::new(original(channel, 2).message_id),
            persistence,
        )
        .await;
    assert!(removed.persistence_error.is_none());
    assert_eq!(
        removed.removed.unwrap().message_id.get(),
        original(channel, 2).message_id
    );
    assert_eq!(
        submit_claim(&mailbox, channel, claim).await,
        Ok(Completion::Submitted),
        "cancelling an arrival outside the claimed unit cannot revoke that claim"
    );
    assert!(
        snapshot(&mailbox).await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn follower_arrival_during_a_watched_modal_survives_restart_in_fifo_order() {
    let _root = TestRuntimeRootGuard::with_isolated_config();
    let channel = 7_273_973;
    let runtime = |paused| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(paused)
            .build()
            .unwrap()
    };
    let (queue, now) = runtime(true).block_on(watched_queue(channel));
    runtime(false).block_on(deliver_after_restart(channel, queue, now));
}

async fn watched_queue(channel: u64) -> ((std::path::PathBuf, String), u64) {
    use crate::services::claude_tui::busy_inject::Screen;
    use crate::services::discord::make_shared_data_for_tests;
    use crate::services::discord::queue_io::input_owner::{held_watch, ingress};
    use crate::services::turn_orchestrator::pending_queue_item_to_intervention;
    use crate::services::turn_orchestrator::queued_head::v2::actor::v2_queue;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use poise::serenity_prelude::ChannelId;

    test_clock::pin(channel, 10_000);
    let id = ChannelId::new(channel);
    let mut shared = make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().router_ports.owner_wake = |_, id| {
        let drive = lane(id.get()).request().as_ref().unwrap().drive.clone();
        wake(drive);
    };
    let generation = crate::services::discord::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "1").unwrap();
    let mailbox = shared.mailbox(id);
    let (path, namespace) =
        v2_queue(&shared.queue_persistence_context(&shared.provider), id).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    mailbox
        .v2_adopt(path.clone(), namespace.clone())
        .await
        .unwrap();
    assert!(matches!(
        admit(
            &mailbox,
            &super::original(channel, 0),
            AdmissionTicket::new()
        )
        .await,
        super::super::super::admission::Admission::Accepted(_)
    ));

    let held = Arc::new(Notify::new());
    let settled_modal = held.clone();
    let admitted_at = Arc::new(OnceLock::new());
    let arrival_time = admitted_at.clone();
    let cut = Arc::new(OnceLock::new());
    let (during_retry, source) = (cut.clone(), path.clone());
    let retry = Arc::new(Notify::new());
    let retried = retry.clone();
    let (reads, mut observed) = tokio::sync::mpsc::unbounded_channel();
    let answer = move |_: &str| {
        if arrival_time.get() == Some(&Instant::now()) {
            during_retry.get_or_init(|| std::fs::read(&source).unwrap());
        }
        let (reads, admission) = (reads.clone(), arrival_time.clone());
        held_watch::arm(
            channel,
            Box::new(move || {
                if admission.get().is_some() {
                    let _ = reads.send(());
                }
                Screen::Blocked
            }),
        );
        retried.notify_waiters();
        Completion::Held(NoKey::new(Cause::Modal, MODAL))
    };
    wake(Arc::new(Drive {
        shutdown: None,
        mailbox: mailbox.clone(),
        channel,
        handoff: handoff(mailbox.clone(), channel, |_| Box::pin(async {}), answer),
        settled: Some(Arc::new(move || {
            settled_modal.notify_one();
            Box::pin(async {})
        })),
        notice: None,
    }));
    await_within(held.notified(), WAIT_CAP).await;
    let mut arrival = super::original(channel, 1);
    arrival.message_id = 1_500_000_000_000_006_731;
    arrival.source_message_ids = vec![arrival.message_id];
    let raw = pending_queue_item_to_intervention(
        arrival,
        std::time::SystemTime::now(),
        std::time::Instant::now(),
    );
    let (entered, pending) = tokio::sync::oneshot::channel();
    let (release, resume) = tokio::sync::oneshot::channel();
    let enqueue = ingress::BEFORE_RESUME.scope(
        std::cell::RefCell::new(Some((entered, resume))),
        ingress::enqueue(&shared, &shared.provider, id, &raw),
    );
    let during_modal_retry = async {
        pending.await.unwrap();
        retry.notified().await;
        release.send(()).unwrap();
    };
    let (outcome, ()) = await_within(
        async { tokio::join!(enqueue, during_modal_retry) },
        WAIT_CAP,
    )
    .await;
    let outcome = outcome.unwrap();
    assert!(outcome.enqueued, "{:?}", outcome.persistence_error);
    admitted_at.set(Instant::now()).unwrap();
    await_within(
        async {
            for _ in 0..2 {
                observed.recv().await.expect("screen probe alive");
            }
        },
        WAIT_CAP,
    )
    .await;

    let queue = if let Some(saved) = cut.get() {
        let copy = path.with_extension("crash.json");
        std::fs::write(&copy, saved).unwrap();
        copy
    } else {
        path
    };
    ((queue, namespace), wall_ms(channel))
}

async fn deliver_after_restart(channel: u64, queue: (std::path::PathBuf, String), now: u64) {
    use crate::services::discord::queue_io::input_owner::recovery;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use poise::serenity_prelude::ChannelId;

    test_clock::pin(channel, now);
    let id = ChannelId::new(channel);
    let registry = ChannelMailboxRegistry::default();
    let restored = registry.handle(id);
    recovery::recover_owner(&restored, queue, None, ("claude", channel, now))
        .await
        .unwrap();
    let (sent, mut delivered) = tokio::sync::mpsc::unbounded_channel();
    wake(Arc::new(Drive {
        shutdown: None,
        mailbox: restored.clone(),
        channel,
        handoff: handoff(
            restored.clone(),
            channel,
            |_| Box::pin(async {}),
            move |frame| {
                sent.send(frame.to_owned()).unwrap();
                Completion::Submitted
            },
        ),
        settled: None,
        notice: None,
    }));
    await_within(
        async {
            for expected in ["input 0", "input 1"] {
                assert_eq!(delivered.recv().await.as_deref(), Some(expected));
            }
            assert_eq!(delivered.recv().await, None);
        },
        WAIT_CAP,
    )
    .await;
    assert!(!restored.snapshot().await.holds_input());
}
