use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::domain::provider::ProviderKind;
use crate::services::chat::native_owners::ChannelOwner;
use crate::services::chat::queue::input_owner::admission::{AdmissionTicket, admit};
use crate::services::chat::queue::input_owner::effect::{Completion, Leaf, MODAL, PreparedPayload};
use crate::services::chat::queue::input_owner::pump;
use crate::services::chat::queue::input_owner::refusal::{Cause, Failure, NoKey};
use crate::services::claude_tui::owner_input;
use crate::services::tui_input::human_frame::history::v2::native::Intent;
use crate::services::turn_orchestrator::ChannelMailboxRegistry;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
#[path = "drive_tests/claimed_followers_tests.rs"]
mod claimed_followers_tests;
#[path = "drive_tests/retry_wait_tests.rs"]
mod retry_wait_tests;
const NOTICE_START: u64 = 1_800_000_000_000;

#[tokio::test(start_paused = true)]
async fn deadline_settlement_retry_cap_alarms_and_does_not_poison_another_deadline() {
    let alarm = std::cell::Cell::new(None);
    let first_key = 10;
    let never = Instant::now();
    for failures in 0..TICK_FAILURE_CAP - 1 {
        let state = DeadlineRetry::failed(first_key, failures, |why| alarm.set(Some(why)));
        assert_eq!(
            state.next_at(first_key, never),
            Some(Instant::now() + Duration::from_millis(TICK_RETRY_MS))
        );
        assert_eq!(alarm.get(), None);
        tokio::time::advance(Duration::from_millis(TICK_RETRY_MS)).await;
    }
    let exhausted =
        DeadlineRetry::failed(first_key, TICK_FAILURE_CAP - 1, |why| alarm.set(Some(why)));
    assert_eq!(alarm.get(), Some(Alarm::RetryCapReached));
    assert_eq!(exhausted.next_at(first_key, never), None);
    assert_eq!(exhausted.next_at(first_key + 1, never), Some(never));
}

fn original(channel: u64, n: u64) -> PendingQueueItem {
    use crate::services::turn_orchestrator::test_support::queue_item;
    let id = 8_000_000_000_000_006_000 + channel % 100 * 10 + n;
    queue_item(channel, id, 7, 1, format!("input {n}"))
}

async fn owner(
    registry: &ChannelMailboxRegistry,
    channel: u64,
    count: u64,
) -> ChannelMailboxHandle {
    let dir = crate::services::chat::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("claude/input-owner-drive");
    std::fs::create_dir_all(&dir).unwrap();
    let handle = registry.handle(crate::domain::ids::ChannelId::new(channel));
    let path = dir.join(format!("{channel}.json"));
    handle.v2_adopt(path, "input-owner".into()).await.unwrap();
    for n in 0..count {
        let admitted = admit(&handle, &original(channel, n), AdmissionTicket::new()).await;
        assert!(matches!(
            admitted,
            super::super::admission::Admission::Accepted(_)
        ));
    }
    handle
}

fn prepared(channel: u64, text: &str) -> PreparedPayload {
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    PreparedPayload {
        frame: text.into(),
        sources: vec![],
        attempt: json!({"nonce":nonce,"provider":"claude",
            "target":{"host":"herdr_core","owner":format!("drive-{channel}"),"root":"/drive",
                "execution_nonce":nonce},
            "source":{"kind":"pre_source","expected_session_id":null,
                "expected_transcript":null,"binding_watermark":null}}),
    }
}

fn handoff(
    mailbox: ChannelMailboxHandle,
    channel: u64,
    before: impl Fn(&Front) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync + 'static,
    answer: impl Fn(&str) -> Completion + Send + Sync + 'static,
) -> Handoff {
    handoff_through(None, mailbox, channel, before, answer)
}

fn handoff_through(
    native: Option<Arc<ChannelOwner>>,
    mailbox: ChannelMailboxHandle,
    channel: u64,
    before: impl Fn(&Front) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync + 'static,
    answer: impl Fn(&str) -> Completion + Send + Sync + 'static,
) -> Handoff {
    let (before, answer) = (Arc::new(before), Arc::new(answer));
    Arc::new(move |front: Front| {
        let (mailbox, before, answer) = (mailbox.clone(), before.clone(), answer.clone());
        let native = native.clone();
        Box::pin(async move {
            before(&front).await;
            let text = front.1.text.clone();
            let keys = native.is_some();
            let leaf: Leaf = Box::new(move |frame| {
                let completion = answer(&frame);
                if keys && completion == Completion::Submitted {
                    owner_input::ready_payload().map_err(|error| format!("{error:?}"))?;
                    owner_input::start_payload()?;
                    owner_input::keyed();
                }
                if let Completion::NotSent(reason)
                | Completion::Held(reason)
                | Completion::ReadinessHeld(reason) = &completion
                {
                    owner_input::vetoed(reason.as_str());
                }
                Ok(completion)
            });
            let clock = Arc::new(move || test_clock::now(channel).unwrap_or(10_000));
            let prepared = prepared(channel, &text);
            let claim = claim_turn(&mailbox, front.1.message_id, &front).await?;
            let claim = claim.ok_or_else(|| {
                Failure::veto(NoKey::new(Cause::FrontChanged, "front_not_granted"))
            })?;
            let completion = match native {
                Some(owner) => {
                    use futures::FutureExt;
                    let intent = Intent::Follower;
                    pump::submit_channel_front(
                        &mailbox,
                        Some(claim),
                        prepared,
                        intent,
                        clock,
                        leaf,
                        (
                            owner,
                            GrantFence::new(Default::default(), Default::default()),
                            futures::future::ready(Ok(false)).boxed().shared(),
                        ),
                    )
                    .await?
                }
                None => pump::submit_front(&mailbox, Some(claim), prepared, clock, leaf).await?,
            };
            completion.for_handoff()
        })
    })
}

async fn snapshot(handle: &ChannelMailboxHandle) -> serde_json::Value {
    (handle.v2_request(|s| s.as_ref().unwrap().json()).await).unwrap()
}

#[test]
fn late_card_denial_delivers_the_waiting_message_once_pg() {
    waiting_message(86_039_105, None);
}

#[test]
fn late_card_denial_after_restart_delivers_the_waiting_message_once_pg() {
    waiting_message(86_039_106, Some(86_039_107));
}

fn waiting_message(channel: u64, parent: Option<u64>) {
    use super::super::delay_notice::DelayNotice;
    use crate::services::chat::button_cards::fixtures::with_desk;
    use crate::services::session_host::HostKind;
    use crate::services::turn_orchestrator::queued_head::{v2_queue, v2_types::InputLocation};
    use crate::test_support::wait::{WAIT_CAP, await_within};

    with_desk(
        HostKind::HerdrCore,
        (channel, parent),
        false,
        async |desk| {
            let _on = owner_input::force_pre_key_hold_for_test(channel);
            let shared = desk.rig.shared.clone();
            let context = shared.queue_persistence_context(&ProviderKind::Claude);
            let mailbox = shared.mailbox(channel.into());
            mailbox
                .v2_ensure_channel(&context, channel.into())
                .await
                .unwrap();
            let hook = if parent.is_some() {
                desk.folder().await;
                None
            } else {
                Some(desk.permission("Bash", json!({"tool_input":{"command":"pwd"}})))
            };
            let mut card = desk.shown(1).await;
            let drive = Arc::new(Drive {
                channel,
                mailbox: mailbox.clone(),
                shutdown: None,
                settled: None,
                notice: Some(DelayNotice::Discord(shared)),
                handoff: handoff(
                    mailbox.clone(),
                    channel,
                    |_| Box::pin(async {}),
                    |_| Completion::ReadinessHeld(NoKey::new(Cause::Modal, MODAL)),
                ),
            });
            let block = async |n| {
                let item = original(channel, n);
                admit(&mailbox, &item, AdmissionTicket::new()).await;
                let (front, _) = grant(&drive, false, Pass::Wake).await.unwrap();
                assert!((drive.handoff)(front).await.is_err());
                item.message_id
            };
            let start = chrono::Utc::now().timestamp_millis() as u64 - 1_100_000;
            test_clock::pin(channel, start);
            let message = block(0).await;
            if parent.is_some() {
                let (path, namespace) = v2_queue(&context, channel.into()).unwrap();
                mailbox.v2_adopt(path, namespace).await.unwrap();
                mailbox
                    .v2_request(move |s| s.as_mut().unwrap().boot_tick(start + 300_000))
                    .await
                    .unwrap();
                desk.restart(|_| {}).await;
                card = desk.renewed(1, &card).await;
            }
            test_clock::pin(channel, start + 700_000);
            settle_due(&drive, true).await.unwrap();
            assert!(matches!(
                mailbox.v2_input_location(message).await,
                Ok(InputLocation::Queued)
            ));
            let post = desk
                .card(axum::http::Method::POST, 2, "전달 대기")
                .await
                .to_string();
            assert!(
                post.contains(&format!("https://discord.com/channels/12/{channel}/1")),
                "{post}"
            );
            test_clock::pin(channel, start + 1_100_000);
            assert!(desk.press(1, &card, 1).await);
            desk.closed_with(1, "거절").await;
            if let Some(hook) = hook {
                let reply = await_within(hook, WAIT_CAP).await.unwrap();
                assert_eq!(reply["hookSpecificOutput"]["decision"]["behavior"], "deny");
            }
            test_clock::pin(channel, start + 1_600_000);
            settle_due(&drive, false).await.unwrap();
            let (send, mut delivered) = tokio::sync::mpsc::unbounded_channel();
            let submit = handoff(
                mailbox.clone(),
                channel,
                |_| Box::pin(async {}),
                move |text| {
                    send.send(text.to_owned()).unwrap();
                    Completion::Submitted
                },
            );
            for _ in 0..2 {
                if let Some((front, _)) = grant(&drive, false, Pass::Wake).await {
                    submit(front).await.unwrap();
                }
            }
            assert_eq!(delivered.try_recv().as_deref(), Ok("input 0"));
            assert!(delivered.try_recv().is_err());
            let next = block(1).await;
            test_clock::pin(channel, start + 2_210_000);
            settle_due(&drive, false).await.unwrap();
            assert_eq!(
                snapshot(&mailbox).await["retained_inputs"][0]["input"]["original"]["message_id"],
                next
            );
        },
    );
}

async fn settled(handle: &ChannelMailboxHandle) -> serde_json::Value {
    for _ in 0..200 {
        let now = snapshot(handle).await;
        if now["items"].as_array().is_some_and(Vec::is_empty) && now["head_injection"].is_null() {
            return now;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    snapshot(handle).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_drive_per_channel_hands_each_front_on_once_in_order() {
    let registry = ChannelMailboxRegistry::default();
    let channel = 7_272_701;
    let mailbox = owner(&registry, channel, 3).await;
    let (busy, peak) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (b, p, s) = (busy.clone(), peak.clone(), seen.clone());
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (started, resume) = (entered.clone(), release.clone());
    let before = move |front: &Front| {
        let (b, p, s) = (b.clone(), p.clone(), s.clone());
        let (started, resume) = (started.clone(), resume.clone());
        let text = front.1.text.clone();
        Box::pin(async move {
            let now = b.fetch_add(1, Ordering::SeqCst) + 1;
            p.fetch_max(now, Ordering::SeqCst);
            let first = text == "input 0";
            s.lock().unwrap().push(text);
            if first {
                started.notify_one();
                resume.notified().await;
            }
            b.fetch_sub(1, Ordering::SeqCst);
        }) as Pin<Box<dyn Future<Output = ()> + Send>>
    };
    let drive = Arc::new(Drive {
        shutdown: None,
        notice: None,
        mailbox: mailbox.clone(),
        channel,
        handoff: handoff(mailbox.clone(), channel, before, |_| Completion::Submitted),
        settled: None,
    });
    let after = tokio::time::timeout(Duration::from_secs(4), async {
        wake(drive.clone());
        entered.notified().await;
        let peer = drive.clone();
        let (left, right) = tokio::join!(
            tokio::spawn(async move { wake(peer) }),
            tokio::spawn(async move { wake(drive) })
        );
        left.unwrap();
        right.unwrap();
        release.notify_one();
        settled(&mailbox).await
    })
    .await
    .expect("all three wakes and handoffs complete");
    assert!(after["items"].as_array().unwrap().is_empty(), "{after}");
    assert_eq!(*seen.lock().unwrap(), ["input 0", "input 1", "input 2"]);
    assert_eq!(
        peak.load(Ordering::SeqCst),
        1,
        "never two handoffs at a time"
    );
}

#[tokio::test(start_paused = true)]
async fn cancelling_the_last_held_front_stops_its_watch_until_new_input() {
    check_cancelled_hold_watch(false).await;
}

#[tokio::test]
async fn a_front_whose_reservation_was_refused_waits_for_the_next_wake() {
    use crate::services::chat::queue::input_owner::hold_once::front_wait;
    use crate::test_support::wait::{WAIT_CAP, await_within};

    let _root = TestRuntimeRootGuard::with_isolated_config();
    let channel = 7_272_799;
    let mailbox = owner(&ChannelMailboxRegistry::default(), channel, 1).await;
    let handed = Arc::new(AtomicUsize::new(0));
    let (count, queue) = (handed.clone(), mailbox.clone());
    let handoff: Handoff = Arc::new(move |_| {
        let (count, queue) = (count.clone(), queue.clone());
        Box::pin(async move {
            count.fetch_add(1, Ordering::SeqCst);
            let refused = queue.v2_request(move |slot| {
                let owner = slot.as_mut().unwrap();
                let prepared = prepared(channel, "input 0");
                let payload =
                    json!({"frame":"input 0","digest":"","attribution":{},"followers":[]});
                let key = owner.reserve(
                    serde_json::from_value(prepared.attempt).unwrap(),
                    serde_json::from_value(payload).unwrap(),
                )?;
                owner.release_reserved(&key)
            });
            assert!(refused.await.unwrap());
            Err(Failure::veto(NoKey::new(Cause::WriterBusy, "writer busy")))
        })
    });
    let (settled, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let drive = Arc::new(Drive {
        shutdown: None,
        mailbox: mailbox.clone(),
        channel,
        handoff,
        settled: Some(Arc::new(move || {
            let _ = settled.send(());
            Box::pin(async {})
        })),
        notice: None,
    });
    wake(drive.clone());
    assert_eq!(await_within(passes.recv(), WAIT_CAP).await, Some(()));
    assert_eq!(handed.load(Ordering::SeqCst), 1);
    let waiting = front_wait(&mailbox.snapshot().await, channel).unwrap();
    assert_eq!(
        waiting.message_id.map(u64::from),
        Some(original(channel, 0).message_id)
    );
    assert_eq!(waiting.state.as_deref(), Some("WriterBusy"));
}

#[tokio::test(start_paused = true)]
async fn cancelling_the_last_held_front_stops_its_watch_during_settlement() {
    check_cancelled_hold_watch(true).await;
}

async fn check_cancelled_hold_watch(block_settlement: bool) {
    use crate::domain::ids::MessageId;
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::queue::input_owner::held_watch;
    use crate::services::claude_tui::busy_inject::Screen;
    use crate::services::turn_orchestrator::QueuePersistenceContext;
    use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};

    let _root = TestRuntimeRootGuard::with_isolated_config();
    let registry = ChannelMailboxRegistry::default();
    let channel = if block_settlement {
        7_272_788
    } else {
        7_272_798
    };
    let mailbox = await_within(owner(&registry, channel, 1), WAIT_CAP).await;
    let probes = Arc::new(AtomicUsize::new(0));
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let submissions = Arc::new(Mutex::new(Vec::new()));
    let (reads, handed, sent) = (probes.clone(), attempts.clone(), submissions.clone());
    let answer = move |frame: &str| {
        handed.lock().unwrap().push(frame.to_owned());
        if frame == "input 0" {
            let reads = reads.clone();
            held_watch::arm(
                channel,
                Box::new(move || {
                    reads.fetch_add(1, Ordering::Relaxed);
                    Screen::Blocked
                }),
            );
            return Completion::Held(NoKey::new(Cause::Modal, MODAL));
        }
        sent.lock().unwrap().push(frame.to_owned());
        Completion::Submitted
    };
    let (settled, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let barrier = Arc::new(tokio::sync::Notify::new());
    let first_barrier = Mutex::new(block_settlement.then(|| barrier.clone()));
    let drive = Arc::new(Drive {
        shutdown: None,
        mailbox: mailbox.clone(),
        channel,
        handoff: handoff(mailbox.clone(), channel, |_| Box::pin(async {}), answer),
        settled: Some(Arc::new(move || {
            let barrier = first_barrier.lock().unwrap().take();
            let _ = settled.send(());
            Box::pin(async move {
                if let Some(barrier) = barrier {
                    await_within(barrier.notified(), Duration::from_secs(30)).await;
                }
            })
        })),
        notice: None,
    });
    wake(drive.clone());
    assert_eq!(await_within(passes.recv(), WAIT_CAP).await, Some(()));
    assert!(held_watch::has_watch(channel));

    let ctx = QueuePersistenceContext::new(&ProviderKind::Claude, "drive", None);
    let cancelled =
        mailbox.cancel_queued_primary_message(MessageId::new(original(channel, 0).message_id), ctx);
    assert!(await_within(cancelled, WAIT_CAP).await.removed.is_some());
    let before = probes.load(Ordering::Relaxed);
    if block_settlement {
        await_within(
            async {
                while held_watch::has_watch(channel) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            },
            Duration::from_secs(1),
        )
        .await;
        assert!(
            lane(channel, &mailbox).passing.load(Ordering::Relaxed),
            "settlement is still blocked"
        );
        tokio::time::advance(Duration::from_secs(12)).await;
        assert!(!held_watch::has_watch(channel));
        assert_eq!(before, probes.load(Ordering::Relaxed));
        assert!(
            lane(channel, &mailbox).passing.load(Ordering::Relaxed),
            "settlement is still blocked"
        );
        barrier.notify_one();
    }
    poll_within(
        async || {
            lane(channel, &mailbox)
                .request()
                .is_none()
                .then_some(())
                .ok_or_else(|| "drive still running".into())
        },
        WAIT_CAP,
        "empty drive exits",
    )
    .await
    .unwrap();
    assert!(
        !held_watch::has_watch(channel),
        "the empty queue still has a watch"
    );
    let before = probes.load(Ordering::Relaxed);
    tokio::time::advance(Duration::from_secs(12)).await;
    let empty = await_within(snapshot(&mailbox), WAIT_CAP).await;
    assert_eq!(empty["items"], json!([]));
    assert_eq!(before, probes.load(Ordering::Relaxed));
    assert_eq!(*attempts.lock().unwrap(), ["input 0"]);
    assert!(passes.try_recv().is_err());

    let admitted = admit(&mailbox, &original(channel, 1), AdmissionTicket::new()).await;
    assert!(matches!(
        admitted,
        super::super::admission::Admission::Accepted(_)
    ));
    wake(drive);
    assert_eq!(await_within(passes.recv(), WAIT_CAP).await, Some(()));
    assert_eq!(await_within(passes.recv(), WAIT_CAP).await, None);
    assert_eq!(*submissions.lock().unwrap(), ["input 1"]);
    assert_eq!(
        await_within(snapshot(&mailbox), WAIT_CAP).await["items"],
        json!([])
    );
}

#[tokio::test(start_paused = true)]
async fn a_new_hold_outlives_the_watch_of_the_front_it_replaced() {
    use crate::services::claude_tui::busy_inject::Screen;
    use crate::test_support::wait::await_within;
    use std::sync::{atomic::AtomicBool, mpsc};
    let registry = ChannelMailboxRegistry::default();
    let channel = 7_272_709;
    let mailbox = owner(&registry, channel, 2).await;
    test_clock::pin(channel, NOTICE_START);
    let (ready, handed) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(Mutex::new(Vec::new())),
    );
    let wait = Duration::from_secs(20);
    let (entered, on_entered) = tokio::sync::oneshot::channel();
    let (release, on_release) = mpsc::channel();
    let gate = Arc::new(Mutex::new(Some((entered, on_release))));
    let submitted = Arc::new(Mutex::new(Vec::new()));
    let (r, h, sent) = (ready.clone(), handed.clone(), submitted.clone());
    let answer = move |frame: &str| {
        h.lock().unwrap().push(frame.to_string());
        if r.load(Ordering::SeqCst) {
            sent.lock().unwrap().push(frame.to_string());
            return Completion::Submitted;
        }
        let (r, mut gate) = (r.clone(), gate.lock().unwrap().take());
        super::super::held_watch::arm(
            channel,
            Box::new(move || {
                if let Some((entered, release)) = gate.take() {
                    entered.send(()).unwrap();
                    release.recv_timeout(wait).unwrap();
                }
                match r.load(Ordering::SeqCst) {
                    true => Screen::Ready,
                    false => Screen::Blocked,
                }
            }),
        );
        Completion::Held(NoKey::new(Cause::ComposerUnread, "ScreenUnread"))
    };
    let before = |_: &Front| Box::pin(async {}) as Pin<Box<dyn Future<Output = ()> + Send>>;
    let (pass, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let seen = handed.clone();
    let drive = Arc::new(Drive {
        shutdown: None,
        notice: None,
        mailbox: mailbox.clone(),
        channel,
        handoff: handoff(mailbox.clone(), channel, before, answer),
        settled: Some(Arc::new(move || {
            let _ = pass.send(seen.lock().unwrap().last().is_some_and(|s| s == "input 1"));
            Box::pin(async {}) as Pin<Box<dyn Future<Output = ()> + Send>>
        })),
    });
    wake(drive.clone());
    await_within(on_entered, wait)
        .await
        .expect("the first front's watch reads its pane");
    let ctx = crate::services::turn_orchestrator::QueuePersistenceContext::new(
        &crate::domain::provider::ProviderKind::Claude,
        "drive",
        None,
    );
    let first = crate::domain::ids::MessageId::new(original(channel, 0).message_id);
    tokio::time::resume();
    crate::test_support::wait::poll_within(
        async || {
            (!running_for_test(channel))
                .then_some(())
                .ok_or_else(|| "first input is being reserved".into())
        },
        wait,
        "first input can be cancelled",
    )
    .await
    .unwrap();
    tokio::time::pause();
    assert!(
        mailbox
            .cancel_queued_primary_message(first, ctx)
            .await
            .removed
            .is_some()
    );
    wake(drive);
    await_within(async { while !passes.recv().await.unwrap() {} }, wait).await;
    assert_eq!(
        handed.lock().unwrap().last().map(String::as_str),
        Some("input 1"),
        "the new front is held"
    );
    release.send(()).unwrap();
    ready.store(true, Ordering::SeqCst);
    await_within(
        async {
            while snapshot(&mailbox).await["items"] != json!([]) {
                passes.recv().await.unwrap();
            }
        },
        wait,
    )
    .await;
    let after = snapshot(&mailbox).await;
    assert_eq!(after["items"], json!([]), "the new hold was woken: {after}");
    assert_eq!(after["retained_inputs"], json!([]));
    assert_eq!(*submitted.lock().unwrap(), ["input 1"]);
}

#[tokio::test(start_paused = true)]
async fn owner_front_not_delivered_warns_once_through_an_identity_hold() {
    use crate::services::claude_tui::busy_inject::Screen;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use tracing::{Event, Level, Subscriber, field};
    use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

    struct Refusals(Arc<Mutex<Vec<Level>>>);

    impl<S: Subscriber> Layer<S> for Refusals {
        fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
            #[derive(Default)]
            struct RefusalMessage(bool);

            impl field::Visit for RefusalMessage {
                fn record_debug(&mut self, field: &field::Field, value: &dyn std::fmt::Debug) {
                    if field.name() == "message" {
                        self.0 = format!("{value:?}") == "owner front not delivered";
                    }
                }
            }

            if event.metadata().target().ends_with("::input_owner::drive") {
                let mut message = RefusalMessage::default();
                event.record(&mut message);
                if message.0 {
                    self.0.lock().unwrap().push(*event.metadata().level());
                }
            }
        }
    }

    let _root = TestRuntimeRootGuard::with_isolated_config();
    let registry = ChannelMailboxRegistry::default();
    let channel = 7_272_797;
    let mailbox = owner(&registry, channel, 1).await;
    super::test_clock::pin(channel, NOTICE_START);

    let levels = Arc::new(Mutex::new(Vec::new()));
    crate::logging::test_capture::pin_callsite_interest();
    let subscriber = tracing_subscriber::registry().with(Refusals(levels.clone()));
    let _capture = tracing::subscriber::set_default(subscriber);

    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let held_mailbox = mailbox.clone();
    let handoff = Arc::new(move |front: Front| {
        let (mailbox, count) = (held_mailbox.clone(), count.clone());
        Box::pin(async move {
            mailbox
                .v2_request(move |slot| {
                    let owner = slot.as_mut().ok_or("no owner")?;
                    owner.hold_identity(&front, "busy_identity_unproven", NOTICE_START)
                })
                .await
                .expect("identity hold");
            super::super::held_watch::arm(
                channel,
                Box::new(move || {
                    count.fetch_add(1, Ordering::Relaxed);
                    Screen::Unknown
                }),
            );
            Err(Failure::before_key("retire: ProviderRunning"))
        }) as Pin<Box<dyn Future<Output = Result<(), Failure>> + Send>>
    });

    let (pass, mut passes) = tokio::sync::mpsc::unbounded_channel();
    wake(Arc::new(Drive {
        shutdown: None,
        mailbox: mailbox.clone(),
        channel,
        handoff,
        settled: Some(Arc::new(move || {
            pass.send(()).unwrap();
            Box::pin(async {})
        })),
        notice: None,
    }));
    await_within(passes.recv(), WAIT_CAP).await.unwrap();
    assert_eq!(levels.lock().unwrap().len(), 1, "after the handoff");
    let after = await_within(
        async {
            loop {
                passes.recv().await.unwrap();
                let after = snapshot(&mailbox).await;
                if after["items"] == json!([]) {
                    break after;
                }
            }
        },
        WAIT_CAP,
    )
    .await;
    assert_eq!(after["items"], json!([]), "identity hold expired: {after}");
    assert_eq!(after["refused_fronts"].as_array().map(Vec::len), Some(1));
    assert!(
        reads.load(Ordering::Relaxed) > 0,
        "the watch re-read the pane"
    );
    assert_eq!(*levels.lock().unwrap(), [Level::WARN], "after the hold");
}

#[tokio::test(start_paused = true)]
async fn held_watch_warns_once_and_reports_probe_totals() {
    use crate::services::claude_tui::busy_inject::Screen;
    use crate::test_support::wait::{WAIT_CAP, await_within, recv_within};
    use std::sync::atomic::AtomicBool;
    use tracing::{Event, Level, Subscriber, field};
    use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

    type Fields = HashMap<String, String>;
    struct Capture(Arc<Mutex<Vec<(Level, Fields)>>>);

    impl<S: Subscriber> Layer<S> for Capture {
        fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
            let meta = event.metadata();
            if meta.target().ends_with("::input_owner::held_watch")
                || meta.target().ends_with("::input_owner::drive")
            {
                let mut fields = Fields::default();
                event.record(&mut |field: &field::Field, value: &dyn std::fmt::Debug| {
                    fields.insert(field.name().into(), format!("{value:?}"));
                });
                if fields.get("message").is_some_and(|message| {
                    matches!(
                        message.trim_matches('"'),
                        "held watch ended" | "owner front held for 120 seconds"
                    )
                }) {
                    self.0.lock().unwrap().push((*meta.level(), fields));
                }
            }
        }
    }

    let _root = TestRuntimeRootGuard::with_isolated_config();
    let registry = ChannelMailboxRegistry::default();
    let channel = 7_272_753;
    let mailbox = owner(&registry, channel, 1).await;
    let logs = Arc::new(Mutex::new(Vec::new()));
    crate::logging::test_capture::pin_callsite_interest();
    let _capture = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(Capture(logs.clone())),
    );

    let ready = Arc::new(AtomicBool::new(false));
    let delivered = Arc::new(AtomicUsize::new(0));
    let (read, mut reads) = tokio::sync::mpsc::unbounded_channel();
    let (reserved, mut reservations) = tokio::sync::mpsc::unbounded_channel();
    let pause = Arc::new(Mutex::new(None));
    let recheck = pause.clone();
    let (pane, submissions) = (ready.clone(), delivered.clone());
    let answer = move |_: &str| {
        if pane.load(Ordering::SeqCst) {
            submissions.fetch_add(1, Ordering::SeqCst);
            return Completion::Submitted;
        }
        if let Some(resume) = recheck.lock().unwrap().take() {
            reserved.send(()).unwrap();
            recv_within(&resume, WAIT_CAP);
        }
        let (pane, read) = (pane.clone(), read.clone());
        let probe = Box::new(move || {
            let screen = match pane.load(Ordering::SeqCst) {
                true => Screen::Ready,
                false => Screen::Blocked,
            };
            let _ = read.send(());
            screen
        });
        super::super::held_watch::arm(channel, probe);
        Completion::Held(NoKey::new(Cause::Modal, MODAL))
    };
    let (pass, mut passes) = tokio::sync::mpsc::unbounded_channel();
    wake(Arc::new(Drive {
        shutdown: None,
        mailbox: mailbox.clone(),
        channel,
        handoff: handoff(mailbox.clone(), channel, |_| Box::pin(async {}), answer),
        settled: Some(Arc::new(move || {
            let _ = pass.send(());
            Box::pin(async {})
        })),
        notice: None,
    }));
    await_within(passes.recv(), WAIT_CAP).await.unwrap();
    let (release, resume) = std::sync::mpsc::channel();
    *pause.lock().unwrap() = Some(resume);
    await_within(reservations.recv(), WAIT_CAP).await.unwrap();
    tokio::time::advance(Duration::from_secs(2)).await;
    release.send(()).unwrap();
    {
        let logs = logs.lock().unwrap();
        assert!(logs.is_empty(), "blocked recheck ended the hold: {logs:?}");
    }
    await_within(reads.recv(), WAIT_CAP).await.unwrap();
    tokio::time::advance(Duration::from_secs(121)).await;
    let more_blocked_reads = 3;
    for _ in 0..more_blocked_reads {
        await_within(reads.recv(), WAIT_CAP).await.unwrap();
    }
    let events_while_held = logs.lock().unwrap().len();
    ready.store(true, Ordering::SeqCst);
    await_within(async { while passes.recv().await.is_some() {} }, WAIT_CAP).await;
    let actual_probes =
        1 + more_blocked_reads + std::iter::from_fn(|| reads.try_recv().ok()).count();
    assert_eq!(snapshot(&mailbox).await["items"], json!([]));
    assert_eq!(delivered.load(Ordering::SeqCst), 1);
    assert_eq!(events_while_held, 1, "one warning during the hold");
    let logs = logs.lock().unwrap();
    let [(Level::WARN, _), (Level::INFO, summary)] = logs.as_slice() else {
        panic!("expected one warning and one summary, got {logs:?}");
    };
    assert!(matches!(
        summary["reason"].as_str(),
        r#""wake""# | r#""front_left""#
    ));
    assert!(summary["held_ms"].parse::<u64>().unwrap() >= 120_000);
    let recorded_probes = summary["probe_count"].parse::<usize>().unwrap();
    assert!((recorded_probes..=recorded_probes + 1).contains(&actual_probes));
    assert!(summary["probe_elapsed_us"].parse::<u64>().is_ok());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn overlapping_wakes_and_look_make_one_pass_then_recover_a_missed_signal() {
    use crate::services::chat::queue::input_owner::held_watch;
    use crate::services::claude_tui::busy_inject::Screen;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use std::sync::atomic::AtomicBool;

    let _root = TestRuntimeRootGuard::with_isolated_config();
    let registry = ChannelMailboxRegistry::default();
    let channel = 7_273_968;
    let mailbox = owner(&registry, channel, 1).await;
    let attempts = Arc::new(AtomicUsize::new(0));
    let ready = Arc::new(AtomicBool::new(false));
    let release = Arc::new(Notify::new());
    let (entered, mut inside) = tokio::sync::mpsc::unbounded_channel();
    let (read, mut reads) = tokio::sync::mpsc::unbounded_channel();
    let before = {
        let (attempts, release) = (attempts.clone(), release.clone());
        move |_: &Front| {
            let wait = attempts.fetch_add(1, Ordering::SeqCst) == 1;
            let (entered, release) = (entered.clone(), release.clone());
            Box::pin(async move {
                if wait {
                    entered.send(()).unwrap();
                    release.notified().await;
                }
            }) as Pin<Box<dyn Future<Output = ()> + Send>>
        }
    };
    let answer = {
        let ready = ready.clone();
        move |_: &str| {
            if ready.load(Ordering::SeqCst) {
                return Completion::Submitted;
            }
            let (ready, read) = (ready.clone(), read.clone());
            held_watch::arm(
                channel,
                Box::new(move || {
                    read.send(()).unwrap();
                    if ready.load(Ordering::SeqCst) {
                        Screen::Ready
                    } else {
                        Screen::Blocked
                    }
                }),
            );
            Completion::Held(NoKey::new(Cause::Modal, MODAL))
        }
    };
    let (pass, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let drive = Arc::new(Drive {
        shutdown: None,
        mailbox: mailbox.clone(),
        channel,
        handoff: handoff(mailbox.clone(), channel, before, answer),
        settled: Some(Arc::new(move || {
            let _ = pass.send(());
            Box::pin(async {})
        })),
        notice: None,
    });
    wake(drive.clone());
    await_within(passes.recv(), WAIT_CAP).await.unwrap();
    assert!(held_watch::has_watch(channel));
    wake(drive.clone());
    wake(drive);
    await_within(inside.recv(), WAIT_CAP).await.unwrap();
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::time::resume();
    let extra = tokio::time::timeout(Duration::from_millis(100), reads.recv()).await;
    tokio::time::pause();
    assert!(
        extra.is_err(),
        "a due look must not observe the same front during its requested handoff"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    release.notify_one();
    await_within(passes.recv(), WAIT_CAP).await.unwrap();
    ready.store(true, Ordering::SeqCst);
    await_within(passes.recv(), WAIT_CAP).await.unwrap();
    assert_eq!(snapshot(&mailbox).await["items"], json!([]));
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    assert_eq!(await_within(passes.recv(), WAIT_CAP).await, None);
}

#[tokio::test(start_paused = true)]
async fn an_external_wake_rechecks_a_held_front_before_the_timer() {
    use crate::test_support::wait::{WAIT_CAP, await_within};

    let registry = ChannelMailboxRegistry::default();
    for (channel, cause, reason) in [
        (7_272_704, Cause::Modal, MODAL),
        (7_272_714, Cause::ComposerUnread, "ScreenUnread"),
        (7_272_734, Cause::PaneUnavailable, "PaneUnavailable"),
        (7_272_744, Cause::WriterBusy, "LockContended"),
    ] {
        let mailbox = await_within(owner(&registry, channel, 1), WAIT_CAP).await;
        let calls = Arc::new(AtomicUsize::new(0));
        let attempted = calls.clone();
        let answer = move |_: &str| match attempted.fetch_add(1, Ordering::SeqCst) {
            0 => Completion::Held(NoKey::new(cause, reason)),
            _ => Completion::Submitted,
        };
        let (settled, mut passes) = tokio::sync::mpsc::unbounded_channel();
        let drive = Arc::new(Drive {
            shutdown: None,
            notice: None,
            mailbox: mailbox.clone(),
            channel,
            handoff: handoff(mailbox.clone(), channel, |_| Box::pin(async {}), answer),
            settled: Some(Arc::new(move || {
                let _ = settled.send(());
                Box::pin(async {})
            })),
        });
        wake(drive.clone());
        await_within(passes.recv(), WAIT_CAP).await.unwrap();
        let between = await_within(snapshot(&mailbox), WAIT_CAP).await;
        assert_eq!(
            between["items"][0]["text"], "input 0",
            "{reason}: {between}"
        );
        assert_eq!(between["retained_inputs"], json!([]), "{reason}: {between}");

        tokio::time::advance(Duration::from_millis(100)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1, "{reason}: before wake");
        wake(drive);
        await_within(passes.recv(), Duration::from_millis(500))
            .await
            .unwrap();
        let after = await_within(snapshot(&mailbox), WAIT_CAP).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2, "{reason}: {after}");
        assert_eq!(after["items"], json!([]), "{reason} delivered: {after}");
        assert_eq!(after["retained_inputs"], json!([]), "{reason}: {after}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_next_turn_front_waits_out_the_running_turn_while_a_person_goes_ahead() {
    use crate::domain::agent_handoff::InterruptPolicy;
    use crate::domain::ids::{MessageId, UserId};
    use crate::services::provider::CancelToken;
    use crate::test_support::wait::{WAIT_CAP, await_within};

    let registry = ChannelMailboxRegistry::default();
    for (channel, policy, waits) in [
        (7_272_764, InterruptPolicy::NextTurn, true),
        (7_272_774, InterruptPolicy::SameTurn, false),
    ] {
        let mailbox = await_within(owner(&registry, channel, 0), WAIT_CAP).await;
        let running = Arc::new(CancelToken::new());
        let started = mailbox.try_start_turn(running, UserId::new(7), MessageId::new(1));
        assert!(started.await);
        let context = json!({"origin": "headless", "source": "http",
            "metadata": policy.place(None).unwrap()});
        let admitted =
            mailbox.v2_admit_ticket_with_context(original(channel, 0), "t0".into(), context);
        assert!(admitted.await.is_ok());

        let seen = Arc::new(Mutex::new(Vec::new()));
        let handed = seen.clone();
        let before = move |front: &Front| {
            handed.lock().unwrap().push(front.1.text.clone());
            Box::pin(async {}) as Pin<Box<dyn Future<Output = ()> + Send>>
        };
        let (settled, mut passes) = tokio::sync::mpsc::unbounded_channel();
        let drive = Arc::new(Drive {
            shutdown: None,
            notice: None,
            mailbox: mailbox.clone(),
            channel,
            handoff: handoff(mailbox.clone(), channel, before, |_| Completion::Submitted),
            settled: Some(Arc::new(move || {
                let _ = settled.send(());
                Box::pin(async {})
            })),
        });
        wake(drive.clone());
        await_within(passes.recv(), WAIT_CAP).await.unwrap();
        let person = admit(&mailbox, &original(channel, 1), AdmissionTicket::new()).await;
        assert!(matches!(
            person,
            super::super::admission::Admission::Accepted(_)
        ));
        wake(drive.clone());
        await_within(passes.recv(), WAIT_CAP).await.unwrap();
        let during = if waits {
            vec!["input 1"]
        } else {
            vec!["input 0", "input 1"]
        };
        assert_eq!(*seen.lock().unwrap(), during, "{policy:?}");

        let _ = mailbox.hard_stop().await;
        wake(drive);
        await_within(passes.recv(), WAIT_CAP).await.unwrap();
        let mut after = during;
        if waits {
            after.push("input 0");
        }
        assert_eq!(*seen.lock().unwrap(), after, "{policy:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reserve_that_did_not_commit_stops_the_drive_until_the_next_wake() {
    let registry = ChannelMailboxRegistry::default();
    let channel = 7_272_711;
    let mailbox = owner(&registry, channel, 1).await;
    let path = crate::services::chat::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join(format!("claude/input-owner-drive/{channel}.json"));
    let bytes = std::fs::read(&path).unwrap();
    std::fs::write(&path, [&bytes[..], b"\n"].concat()).unwrap();
    let (handed, sent) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (h, n) = (handed.clone(), sent.clone());
    let before = move |_: &Front| {
        h.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {}) as Pin<Box<dyn Future<Output = ()> + Send>>
    };
    let answer = move |_: &str| {
        n.fetch_add(1, Ordering::SeqCst);
        Completion::Submitted
    };
    let (finished, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let drive = Arc::new(Drive {
        shutdown: None,
        notice: None,
        mailbox: mailbox.clone(),
        channel,
        handoff: handoff(mailbox.clone(), channel, before, answer),
        settled: Some(Arc::new(move || {
            let _ = finished.send(());
            Box::pin(async {})
        })),
    });
    wake(drive.clone());
    tokio::time::timeout(Duration::from_millis(300), passes.recv())
        .await
        .unwrap()
        .unwrap();
    let counts = (handed.load(Ordering::SeqCst), sent.load(Ordering::SeqCst));
    assert_eq!(counts, (1, 0), "one handoff for the wake, no content");
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(
        snapshot(&mailbox).await["items"].as_array().unwrap().len(),
        1
    );
    wake(drive);
    let after = settled(&mailbox).await;
    assert!(after["items"].as_array().unwrap().is_empty(), "{after}");
    assert_eq!(sent.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claim_reserves_only_as_its_owners_current_claim() {
    let registry = ChannelMailboxRegistry::default();
    let (a, b) = (
        owner(&registry, 7_272_712, 0).await,
        owner(&registry, 7_272_713, 0).await,
    );
    let (item, ticket) = (original(7_272_712, 0), AdmissionTicket::new());
    for mailbox in [&a, &b] {
        let admitted = admit(mailbox, &item, ticket.clone()).await;
        assert!(matches!(
            admitted,
            super::super::admission::Admission::Accepted(_)
        ));
    }
    let claim = |mailbox: ChannelMailboxHandle| async move {
        let granted = mailbox.v2_request(|slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            let front = owner.front().ok_or("no front")?;
            owner.grant_front(&front).map(|_| front)
        });
        let front = granted.await.unwrap();
        claim_turn(&mailbox, front.1.message_id, &front)
            .await
            .unwrap()
            .unwrap()
    };
    let sent = Arc::new(AtomicUsize::new(0));
    let submit = |mailbox: ChannelMailboxHandle, claim: FrontClaim| {
        let counted = sent.clone();
        let leaf: Leaf = Box::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(Completion::Submitted)
        });
        let prepared = prepared(7_272_713, "x");
        async move {
            pump::submit_front(&mailbox, Some(claim), prepared, Arc::new(|| 10_000), leaf).await
        }
    };
    let (of_a, earlier) = (claim(a.clone()).await, claim(b.clone()).await);
    let current = claim(b.clone()).await;
    let refused = Err(Failure::veto(NoKey::new(
        Cause::FrontChanged,
        "front_not_granted",
    )));
    assert_eq!(
        submit(b.clone(), of_a).await,
        refused,
        "another owner's claim"
    );
    assert_eq!(
        submit(b.clone(), earlier).await,
        refused,
        "an earlier claim"
    );
    assert_eq!(sent.load(Ordering::SeqCst), 0);
    assert_eq!(submit(b.clone(), current).await, Ok(Completion::Submitted));
    assert_eq!(sent.load(Ordering::SeqCst), 1);
}

async fn admit_named(handle: &ChannelMailboxHandle, channel: u64, id: u64) {
    let context = json!({"caller": id});
    let admitted =
        handle.v2_admit_ticket_with_context(original(channel, id), format!("t{id}"), context);
    assert!(admitted.await.is_ok(), "{id}");
}

async fn standing(handle: &ChannelMailboxHandle, channel: u64) -> Vec<String> {
    let queued = snapshot(handle).await["items"].as_array().unwrap().clone();
    let mut seen = Vec::new();
    for item in queued {
        let id = item["message_id"].as_u64().unwrap() - original(channel, 0).message_id;
        let bind = handle
            .v2_exact_turn(original(channel, id), format!("t{id}"))
            .await
            .unwrap();
        let context = handle.v2_admission_context(original(channel, id), format!("t{id}"));
        seen.push(format!(
            "{id}:{bind:?}:{}",
            context.await.unwrap().unwrap_or_default()
        ));
    }
    seen
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_requeue_beside_a_live_head_keeps_every_ticket_through_its_hold() {
    let _root = TestRuntimeRootGuard::new();
    let channel = 7_272_791;
    let dir = crate::services::chat::runtime_store::discord_pending_queue_root().unwrap();
    let file = dir.join(format!("claude/input-owner-drive/{channel}.json"));
    let adopt = || async {
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(crate::domain::ids::ChannelId::new(channel));
        handle
            .v2_adopt(file.clone(), "input-owner".into())
            .await
            .unwrap();
        (registry, handle)
    };
    let (registry, handle) = adopt().await;
    for id in [1, 2] {
        admit_named(&handle, channel, id).await;
    }
    let reserved = handle.v2_request(|slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        let attempt = serde_json::from_value(json!({"nonce":"old","provider":"claude",
            "target":{"host":"tmux","owner":"old-pane","root":"/old","execution_nonce":"e"},
            "source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,
                "binding_watermark":null}}))
        .map_err(|e| e.to_string())?;
        owner.reserve_unit(attempt, |i| Some((String::new(), i.text.clone())))?;
        owner.json()
    });
    let mut state = reserved.await.unwrap();
    drop((handle, registry));
    let head = state["head_injection"].take();
    state["items"] = json!([]);
    state["retained_inputs"] = json!([{"input":head,"disposition":"known_not_sent",
        "reason":{"kind":"rejected","reason":"known_not_sent: vetoed: NotBusy"},
        "notice":{"kind":"retained_retry_required","enqueued":false}}]);
    std::fs::write(&file, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    let (registry, mailbox) = adopt().await;
    for id in [0, 3] {
        admit_named(&mailbox, channel, id).await;
    }
    let requeued = Arc::new(AtomicUsize::new(0));
    let (r, m) = (requeued.clone(), mailbox.clone());
    let answer = move |_: &str| {
        let moved = m.v2_request(|s| {
            s.as_mut()
                .unwrap()
                .requeue_known_not_sent()
                .map(|v| v.len())
        });
        r.store(
            tokio::runtime::Handle::current().block_on(moved).unwrap(),
            Ordering::SeqCst,
        );
        Completion::Held(NoKey::new(Cause::Modal, MODAL))
    };
    let before = |_: &Front| Box::pin(async {}) as Pin<Box<dyn Future<Output = ()> + Send>>;
    let handoff = handoff(mailbox.clone(), channel, before, answer);
    let (front, _) = grant(
        &Drive {
            shutdown: None,
            notice: None,
            mailbox: mailbox.clone(),
            channel,
            handoff: handoff.clone(),
            settled: None,
        },
        false,
        Pass::Wake,
    )
    .await
    .unwrap();
    assert_eq!(
        handoff(front).await,
        Err(Failure::veto(NoKey::new(Cause::Modal, MODAL)))
    );
    assert_eq!(requeued.load(Ordering::SeqCst), 1);
    let expected: Vec<String> = [0, 1, 2, 3]
        .iter()
        .map(|id| format!("{id}:NotArmed:{}", json!({"caller": id})))
        .collect();
    assert_eq!(standing(&mailbox, channel).await, expected);
    drop((mailbox, registry));
    let (_registry, mailbox) = adopt().await;
    assert_eq!(
        standing(&mailbox, channel).await,
        expected,
        "after re-adoption"
    );
}

async fn equal_copy(channel: u64, told: bool) -> (ChannelMailboxRegistry, ChannelMailboxHandle) {
    let dir = crate::services::chat::runtime_store::discord_pending_queue_root().unwrap();
    let file = dir.join(format!("claude/input-owner-drive/{channel}.json"));
    let adopt = |file: std::path::PathBuf| async move {
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(crate::domain::ids::ChannelId::new(channel));
        handle.v2_adopt(file, "input-owner".into()).await.unwrap();
        (registry, handle)
    };
    let (registry, handle) = adopt(file.clone()).await;
    for id in [1, 2, 3] {
        admit_named(&handle, channel, id).await;
    }
    let last = original(channel, 3).message_id;
    let reserved = handle.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        let attempt = serde_json::from_value(json!({"nonce":"old","provider":"claude",
            "target":{"host":"tmux","owner":"old-pane","root":"/old","execution_nonce":"e"},
            "source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,
                "binding_watermark":null}}))
        .map_err(|e| e.to_string())?;
        let unit =
            |i: &PendingQueueItem| (i.message_id != last).then(|| (String::new(), i.text.clone()));
        owner.reserve_unit(attempt, unit)?;
        owner.json()
    });
    let mut state = reserved.await.unwrap();
    drop((handle, registry));
    let head = state["head_injection"].take();
    let items = state["items"].as_array().unwrap().clone();
    state["items"] = json!([items[0], items[2]]);
    let binds = state["admission_binds"].as_array_mut().unwrap();
    for bind in binds.iter_mut().filter(|b| b["at"]["kind"] == "queued") {
        bind["at"]["index"] = json!(1);
    }
    let first = (binds.iter())
        .find(|b| b["receipt"].as_str().unwrap().starts_with("tk:t1:"))
        .unwrap()
        .clone();
    let digest = first["receipt"].as_str().unwrap()["tk:t1:".len()..].to_string();
    let receipt = format!("tk:t1b:{digest}");
    let mut context = first["context"].clone();
    context["execution"] = json!({"caller": "1b"});
    binds.push(
        json!({"receipt":receipt,"at":{"kind":"queued","index":0,"item":digest},
        "context":context}),
    );
    state["admission_receipts"]
        .as_array_mut()
        .unwrap()
        .push(json!(receipt));
    state["retained_inputs"] = json!([{"input":head,"disposition":"known_not_sent",
        "reason":{"kind":"rejected","reason":"known_not_sent: vetoed: NotBusy"},
        "notice":{"kind":"retained_retry_required","enqueued":told}}]);
    std::fs::write(&file, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    adopt(file).await
}

async fn requeued(mailbox: &ChannelMailboxHandle) -> usize {
    let moved = mailbox.v2_request(|s| s.as_mut().unwrap().requeue_known_not_sent());
    moved.await.unwrap().len()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_tickets_of_an_equal_copy_settle_with_the_attempt_that_submits_it() {
    let _root = TestRuntimeRootGuard::new();
    let channel = 7_272_792;
    let (_registry, mailbox) = equal_copy(channel, false).await;
    assert_eq!(requeued(&mailbox).await, 1);
    let answered = AtomicUsize::new(0);
    let answer = move |_: &str| match answered.fetch_add(1, Ordering::SeqCst) {
        0 => Completion::Held(NoKey::new(Cause::Modal, MODAL)),
        _ => Completion::Submitted,
    };
    let before = |_: &Front| Box::pin(async {}) as Pin<Box<dyn Future<Output = ()> + Send>>;
    let handoff = handoff(mailbox.clone(), channel, before, answer);
    let drive = Drive {
        shutdown: None,
        notice: None,
        mailbox: mailbox.clone(),
        channel,
        handoff: handoff.clone(),
        settled: None,
    };
    let (front, _) = grant(&drive, false, Pass::Wake).await.unwrap();
    assert_eq!(
        handoff(front).await,
        Err(Failure::veto(NoKey::new(Cause::Modal, MODAL)))
    );
    let (front, _) = grant(&drive, false, Pass::Wake).await.unwrap();
    assert_eq!(front.1.message_id, original(channel, 1).message_id);
    assert_eq!(handoff(front).await, Ok(()));
    let bind = |ticket: &str| mailbox.v2_exact_turn(original(channel, 1), ticket.to_string());
    let (own, copy) = (bind("t1").await.unwrap(), bind("t1b").await.unwrap());
    assert!(format!("{own:?}").starts_with("Settled("), "{own:?}");
    assert_eq!(format!("{own:?}"), format!("{copy:?}"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_told_inputs_equal_queued_copy_is_never_submitted() {
    let _root = TestRuntimeRootGuard::new();
    let channel = 7_272_793;
    let (_registry, mailbox) = equal_copy(channel, true).await;
    assert_eq!(requeued(&mailbox).await, 0);
    let frames = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = frames.clone();
    let answer = move |frame: &str| {
        seen.lock().unwrap().push(frame.to_string());
        Completion::Submitted
    };
    let before = |_: &Front| Box::pin(async {}) as Pin<Box<dyn Future<Output = ()> + Send>>;
    let handoff = handoff(mailbox.clone(), channel, before, answer);
    let drive = Drive {
        shutdown: None,
        notice: None,
        mailbox: mailbox.clone(),
        channel,
        handoff: handoff.clone(),
        settled: None,
    };
    for _ in 0..4 {
        let Some((front, _)) = grant(&drive, false, Pass::Wake).await else {
            break;
        };
        assert_eq!(handoff(front).await, Ok(()));
    }
    assert_eq!(*frames.lock().unwrap(), ["input 3"]);
    let state = snapshot(&mailbox).await;
    assert_eq!(
        state["retained_inputs"].as_array().map(Vec::len),
        Some(1),
        "{state}"
    );
    let copy = mailbox.v2_exact_turn(original(channel, 1), "t1b".into());
    assert_eq!(format!("{:?}", copy.await.unwrap()), "NotArmed");
}

async fn claimed_with_due(
    registry: &ChannelMailboxRegistry,
    channel: u64,
) -> (ChannelMailboxHandle, Option<FrontClaim>) {
    let mailbox = owner(registry, channel, 1).await;
    let front = mailbox.v2_request(|slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        let front = owner.front().ok_or("no front")?;
        owner.hold_readiness(&front, "test", 1_000)?;
        owner.grant_front(&front)?;
        Ok(front)
    });
    let front = front.await.unwrap();
    let claim = claim_turn(&mailbox, front.1.message_id, &front)
        .await
        .unwrap();
    (mailbox, claim)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_leaf_that_gives_up_before_any_key_past_the_due_refuses_the_input() {
    let (registry, channel) = (ChannelMailboxRegistry::default(), 7_272_784);
    let (mailbox, claim) = claimed_with_due(&registry, channel).await;
    let leaf: Leaf = Box::new(|_| {
        owner_input::vetoed("unproven: Retained");
        Ok(Completion::NotSent(NoKey::new(
            Cause::Other,
            "unproven: Retained",
        )))
    });
    let prepared = prepared(channel, "input 0");
    let ran = pump::submit_front(&mailbox, claim, prepared, Arc::new(|| 11_000), leaf).await;
    assert!(matches!(ran, Ok(Completion::NotSent(_))), "{ran:?}");
    let after = snapshot(&mailbox).await;
    assert_eq!(after["items"], json!([]), "{after}");
    assert!(
        after["retained_inputs"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "{after}"
    );
    assert_eq!(
        after["refused_inputs"].as_array().map(Vec::len),
        Some(1),
        "{after}"
    );
    assert_eq!(
        after["refused_inputs"][0]["notice"]["enqueued"], false,
        "{after}"
    );
    assert!(
        !after.to_string().contains("input 0"),
        "no body is kept: {after}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_due_is_judged_before_paste_and_never_after_an_approved_first_key() {
    let registry = ChannelMailboxRegistry::default();
    for (channel, ready_at, delivered) in [(7_272_794, 11_000, false), (7_272_804, 10_999, true)] {
        let (mailbox, claim) = claimed_with_due(&registry, channel).await;
        let (keys, now) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(ready_at)),
        );
        let (k, n) = (keys.clone(), now.clone());
        let leaf: Leaf = Box::new(move |_| {
            if owner_input::ready_payload().is_err() {
                return Ok(Completion::Refused(NoKey::new(
                    Cause::OwnerRefused,
                    "owner_refused",
                )));
            }
            owner_input::start_payload().unwrap();
            owner_input::keyed();
            k.fetch_add(1, Ordering::SeqCst);
            n.store(11_000, Ordering::SeqCst);
            k.fetch_add(1, Ordering::SeqCst);
            Ok(Completion::Submitted)
        });
        let clock = Arc::new(move || now.load(Ordering::SeqCst) as u64);
        let ran = pump::submit_front(&mailbox, claim, prepared(channel, "input 0"), clock, leaf);
        let ran = ran.await;
        let after = snapshot(&mailbox).await;
        let (sent, refused) = (
            keys.load(Ordering::SeqCst),
            after["refused_inputs"].as_array(),
        );
        assert_eq!(
            matches!(ran, Ok(Completion::Submitted)),
            delivered,
            "{ran:?} {after}"
        );
        assert_eq!(sent, if delivered { 2 } else { 0 }, "{after}");
        assert_eq!(
            refused.map_or(0, Vec::len),
            usize::from(!delivered),
            "{after}"
        );
        assert_eq!(after["items"], json!([]), "{after}");
        assert!(after["head_injection"].is_null(), "{after}");
    }
}

#[test]
fn idle_observer_and_transition_refusals_keep_the_cap_across_restart() {
    use crate::test_support::wait::{WAIT_CAP, await_within};
    let _root = TestRuntimeRootGuard::with_isolated_config();
    for (channel, cause, refusal) in [
        (7_272_801, Cause::IdleUnobserved, "idle_unobserved"),
        (7_272_802, Cause::Other, "queued intake transition busy"),
    ] {
        let _staged = owner_input::force_pre_key_hold_for_test(channel);
        for (elapsed, initially_queued) in [(0, 1), (300_000, 0)] {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .start_paused(true)
                .build()
                .unwrap();
            runtime.block_on(async {
                test_clock::pin(channel, NOTICE_START + elapsed);
                let registry = ChannelMailboxRegistry::default();
                let mailbox =
                    await_within(owner(&registry, channel, initially_queued), WAIT_CAP).await;
                await_within(
                    mailbox.v2_request(move |slot| {
                        slot.as_mut().unwrap().boot_tick(NOTICE_START + elapsed)
                    }),
                    WAIT_CAP,
                )
                .await
                .unwrap();
                let claimed = mailbox.clone();
                let handoff: Handoff = Arc::new(move |front| {
                    let mailbox = claimed.clone();
                    Box::pin(async move {
                        let claim = claim_turn(&mailbox, front.1.message_id, &front);
                        assert!(await_within(claim, WAIT_CAP).await?.is_some());
                        Err(Failure::veto(NoKey::new(cause, refusal)))
                    })
                });
                let (pass, mut passes) = tokio::sync::mpsc::unbounded_channel();
                wake(Arc::new(Drive {
                    shutdown: None,
                    mailbox: mailbox.clone(),
                    channel,
                    handoff,
                    settled: Some(Arc::new(move || {
                        let _ = pass.send(());
                        Box::pin(async {})
                    })),
                    notice: None,
                }));
                await_within(passes.recv(), WAIT_CAP).await.unwrap();
                if initially_queued != 0 {
                    return;
                }
                let before_cap = Duration::from_millis(599_999 - elapsed);
                tokio::time::sleep(before_cap).await;
                let before = await_within(snapshot(&mailbox), WAIT_CAP).await;
                assert_eq!(
                    before["items"].as_array().unwrap().len(),
                    1,
                    "{refusal}: {before}"
                );
                while passes.try_recv().is_ok() {}
                await_within(passes.recv(), Duration::from_millis(100))
                    .await
                    .unwrap();
                let after = await_within(snapshot(&mailbox), WAIT_CAP).await;
                assert_eq!(after["items"], json!([]), "{refusal}: {after}");
                let retained = after["retained_inputs"].as_array().unwrap();
                assert_eq!(retained.len(), 1, "{after}");
                assert_eq!(retained[0]["disposition"], "known_not_sent", "{after}");
                assert_eq!(
                    retained[0]["notice"]["kind"], "retained_retry_required",
                    "{after}"
                );
            });
        }
    }
}

#[tokio::test]
async fn imessage_idle_grant_runs_first_as_one_turn() {
    use crate::services::chat::queue::input_owner::admission::{self, Admission};
    let _root = TestRuntimeRootGuard::with_isolated_config();
    let _role = _root.set_value("ADK_IMESSAGE_CHANNEL", "owner");
    let channel = 7_272_983;
    let registry = ChannelMailboxRegistry::default();
    let mailbox = owner(&registry, channel, 1).await;
    for n in [1, 2] {
        let input = original(channel, n);
        let context = json!({"origin":"headless","source":"imessage","metadata":{
            "interrupt_policy":"next_turn","human_input":{"source":"imessage","origin_id":format!("synthetic-{n}")},
            "imessage_channel":{"channel":true}}});
        let result =
            admission::admit_with_context(&mailbox, &input, AdmissionTicket::new(), context).await;
        assert!(matches!(result, Admission::Accepted(_)), "{result:?}");
    }
    let front = grant_stalled_for_tests(mailbox.clone(), channel)
        .await
        .unwrap();
    if cfg!(windows) {
        prefer_idle_imessage(&mailbox, &front).await.unwrap_err();
    } else {
        use crate::services::chat::input::start::provider_dispatch::owner_input::owner_drive;
        let drive = owner_drive(
            (mailbox.clone(), None),
            (ProviderKind::Claude, channel),
            Arc::new(|_| panic!("delivered the waiting Discord input first")),
            None,
        );
        (drive.handoff)(front).await.unwrap_err();
    }
    let front = grant_stalled_for_tests(mailbox.clone(), channel)
        .await
        .unwrap();
    assert_eq!(front.1.text, "input 1");
    let claim = claim_turn(&mailbox, front.1.message_id, &front)
        .await
        .unwrap()
        .unwrap();
    assert!(claim.followers().is_empty());
}

#[tokio::test]
async fn imessage_held_by_a_survived_turn_keeps_the_person_in_front() {
    use crate::services::chat::queue::input_owner::admission::{self, Admission};
    let _root = TestRuntimeRootGuard::with_isolated_config();
    let channel = 7_272_984;
    let registry = ChannelMailboxRegistry::default();
    let mailbox = owner(&registry, channel, 0).await;
    let context = json!({"origin":"headless","source":"imessage","metadata":{
        "interrupt_policy":"next_turn","human_input":{"source":"imessage","origin_id":"synthetic-1"},
        "imessage_channel":{"channel":true}}});
    let first = admission::admit_with_context(
        &mailbox,
        &original(channel, 1),
        AdmissionTicket::new(),
        context,
    )
    .await;
    assert!(matches!(first, Admission::Accepted(_)), "{first:?}");
    let second = admit(&mailbox, &original(channel, 2), AdmissionTicket::new()).await;
    assert!(matches!(second, Admission::Accepted(_)), "{second:?}");
    let front = grant_stalled_for_tests(mailbox.clone(), channel)
        .await
        .unwrap();
    assert_eq!(front.1.text, "input 1");
    let moved = mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            owner.end_episode_for_turn(&front)?;
            owner.hold_front(&front)?;
            owner.prefer_person(&front, |_| true)
        })
        .await
        .unwrap();
    assert!(moved);
    let next = grant_stalled_for_tests(mailbox, channel).await.unwrap();
    assert_eq!(next.1.text, "input 2");
}
