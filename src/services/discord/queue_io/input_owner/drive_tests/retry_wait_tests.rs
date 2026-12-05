//! A restarted owner keeps its front's retry wait: the drive grants nothing before the due, and
//! the deadline that pass arms is the wake that hands the front on.
use super::*;
use crate::services::discord::queue_io::input_owner::delay_notice::{DelayNotice, Request, Sender};
use crate::services::discord::queue_io::input_owner::held_watch;
use crate::services::turn_orchestrator::RetryWaitCause;
use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
use poise::serenity_prelude::MessageId;
use std::pin::Pin;

/// One hold, whatever its error's detail, logs once and keeps its watch, whose end hands on to the
/// newest probe; a gone watch takes the next one, and A→B→A or a new original is a new hold.
#[tokio::test]
async fn repeated_wakes_of_one_typed_hold_warn_and_arm_once_until_its_hold_changes() {
    use crate::services::provider::ProviderKind;
    use crate::services::turn_orchestrator::QueuePersistenceContext;
    use poise::serenity_prelude::MessageId;
    use tracing::{Event, Level, Subscriber, field};
    use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

    struct Warns(Arc<AtomicUsize>);

    impl field::Visit for Warns {
        fn record_debug(&mut self, field: &field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" && format!("{value:?}") == "owner front not delivered" {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    impl<S: Subscriber> Layer<S> for Warns {
        fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
            let metadata = event.metadata();
            if *metadata.level() == Level::WARN
                && metadata.target().ends_with("::input_owner::drive")
            {
                event.record(&mut Self(self.0.clone()));
            }
        }
    }

    let _root = TestRuntimeRootGuard::with_isolated_config();
    let registry = ChannelMailboxRegistry::default();
    let channel = 7_272_796;
    let mailbox = await_within(owner(&registry, channel, 2), WAIT_CAP).await;
    let warns = Arc::new(AtomicUsize::new(0));
    crate::logging::test_capture::pin_callsite_interest();
    let subscriber = tracing_subscriber::registry().with(Warns(warns.clone()));
    let _capture = tracing::subscriber::set_default(subscriber);

    use crate::services::claude_tui::busy_inject::Screen;
    let holds = [
        (0, "Modal: /tmp/pane-a nonce 1"),
        (0, "Modal: /tmp/pane-b nonce 2"),
        (0, "Modal: /tmp/pane-c nonce 3"),
        (0, "Modal: /tmp/pane-d nonce 4"),
        (0, "Modal: /tmp/pane-e nonce 5"),
        (0, "Modal: /tmp/pane-f nonce 6"),
        (0, "CopyMode"),
        (0, MODAL),
        (1, MODAL),
    ];
    let (read, mut reads) = tokio::sync::mpsc::unbounded_channel();
    let held_mailbox = mailbox.clone();
    let step = Arc::new(AtomicUsize::new(0));
    let attempt = step.clone();
    let last_armed = AtomicUsize::new(usize::MAX);
    let handoff: Handoff = Arc::new(move |front| {
        let probe = attempt.load(Ordering::Relaxed);
        let (index, reason) = holds[probe];
        let (mailbox, read) = (held_mailbox.clone(), read.clone());
        // Each scripted wake supplies a probe. Autonomous repeats keep the same observation.
        if last_armed.swap(probe, Ordering::Relaxed) != probe {
            held_watch::arm(
                channel,
                Box::new(move || {
                    let _ = read.send(probe);
                    Screen::Gone
                }),
            );
        }
        Box::pin(async move {
            assert_eq!(front.1.message_id, original(channel, index).message_id);
            let held = mailbox.v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front));
            await_within(held, WAIT_CAP).await.unwrap();
            Err(format!("NotSent({reason:?})"))
        })
    });
    let (pass, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let passed = step.clone();
    let drive = Arc::new(Drive {
        mailbox: mailbox.clone(),
        channel,
        handoff,
        settled: Some(Arc::new(move || {
            let _ = pass.send(passed.load(Ordering::Relaxed));
            Box::pin(async {})
        })),
        notice: None,
    });
    let mut after_each_wake = Vec::new();
    for (index, _) in holds.iter().enumerate() {
        if index == 8 {
            let first = MessageId::new(original(channel, 0).message_id);
            let ctx = QueuePersistenceContext::new(&ProviderKind::Claude, "drive", None);
            let cancelled = mailbox.cancel_queued_primary_message(first, ctx);
            assert!(await_within(cancelled, WAIT_CAP).await.removed.is_some());
        }
        step.store(index, Ordering::Relaxed);
        wake(drive.clone());
        await_within(
            async { while passes.recv().await.unwrap() != index {} },
            WAIT_CAP,
        )
        .await;
        after_each_wake.push(warns.load(Ordering::Relaxed));
        if index == 4 {
            assert!(
                !held_watch::armed(channel),
                "a repeated hold leaves no probe behind"
            );
            let first = await_within(reads.recv(), WAIT_CAP).await;
            assert_eq!(first, Some(0), "the same hold keeps its first watch");
            // That watch ended while the repeats ran: the newest repeat's probe is not lost.
            let spare = await_within(reads.recv(), WAIT_CAP).await;
            assert_eq!(
                spare,
                Some(4),
                "the ended watch hands on to the newest probe"
            );
            let ended = async {
                while held_watch::has_watch(channel) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            await_within(ended, WAIT_CAP).await;
        }
        if index == 5 {
            let next = await_within(reads.recv(), WAIT_CAP).await;
            assert_eq!(
                next,
                Some(5),
                "an ended watch takes the repeated hold's probe"
            );
        }
    }
    assert_eq!(after_each_wake, [1, 1, 1, 1, 1, 1, 2, 3, 4]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restored_retry_wait_grants_nothing_until_its_armed_due_wakes_the_drive() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 7_272_798;
    let now = || chrono::Utc::now().timestamp_millis().max(0) as u64;
    {
        let registry = ChannelMailboxRegistry::default();
        let mailbox = owner(&registry, channel, 1).await;
        let entered = mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            let front = owner.front().ok_or("no front")?;
            assert!(owner.grant_front(&front)?);
            let grant = owner.grant_number_of(&front).ok_or("no grant")?;
            let cause = RetryWaitCause::PendingUnstarted { nonce: "n".into() };
            // The first wait is 30 s: entered 25 s ago, it falls due 5 s from now.
            owner.enter_retry_wait_granted((&front, grant), cause, now() - 25_000)
        });
        assert!(entered.await.unwrap().is_some());
    }
    let path = crate::services::discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join(format!("claude/input-owner-drive/{channel}.json"));
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
    let history = crate::services::tui_input::human_frame::history::v2::Registry::runtime();
    let at = ("claude", channel, now());
    let queue = (path, "input-owner".to_string());
    crate::services::discord::queue_io::input_owner::recovery::recover(
        &mailbox,
        queue,
        history.unwrap(),
        None,
        at,
    )
    .await
    .unwrap();
    let handed = Arc::new(AtomicUsize::new(0));
    let counted = handed.clone();
    let before = move |_: &Front| {
        counted.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {}) as Pin<Box<dyn Future<Output = ()> + Send>>
    };
    let (pass, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let drive = Arc::new(Drive {
        notice: None,
        mailbox: mailbox.clone(),
        channel,
        handoff: handoff(mailbox.clone(), channel, before, |_| Completion::Submitted),
        settled: Some(Arc::new(move || {
            let _ = pass.send(());
            Box::pin(async {})
        })),
    });
    wake(drive);
    await_within(passes.recv(), WAIT_CAP).await.unwrap();
    assert_eq!(
        handed.load(Ordering::SeqCst),
        0,
        "re-adopted, still waiting"
    );
    for _ in 0..750 {
        if handed.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(handed.load(Ordering::SeqCst), 1, "the armed due woke it");
}

#[tokio::test(start_paused = true)]
async fn held_front_rechecks_without_wake_or_arm() {
    let _root = TestRuntimeRootGuard::with_isolated_config();
    let registry = ChannelMailboxRegistry::default();
    let channel = 7_272_794;
    let mailbox = await_within(owner(&registry, channel, 1), WAIT_CAP).await;
    test_clock::pin(channel, NOTICE_START);

    let ready = Arc::new(AtomicBool::new(false));
    let (sent, mut sends) = tokio::sync::mpsc::unbounded_channel();
    let observed = ready.clone();
    let send = handoff(
        mailbox.clone(),
        channel,
        |_| Box::pin(async {}),
        move |frame| {
            if observed.load(Ordering::SeqCst) {
                sent.send(frame.to_owned()).unwrap();
                Completion::Submitted
            } else {
                panic!("a held writer must not reach the leaf");
            }
        },
    );
    let first = AtomicBool::new(true);
    let ready_for_handoff = ready.clone();
    let owner = mailbox.clone();
    let send: Handoff = Arc::new(move |front| {
        let first = first.swap(false, Ordering::SeqCst);
        if !first && ready_for_handoff.load(Ordering::SeqCst) {
            return send(front);
        }
        let owner = owner.clone();
        Box::pin(async move {
            if !first {
                claim_turn(&owner, front.1.message_id, &front)
                    .await?
                    .expect("writer boot entered after the claim");
                owner
                    .v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front))
                    .await?;
                return Err("NotSent(\"writer_boot_held\")".into());
            }
            owner
                .v2_request(move |slot| {
                    let owner = slot.as_mut().unwrap();
                    let grant = owner.grant_number_of(&front).unwrap();
                    let cause = RetryWaitCause::PendingUnstarted { nonce: "n".into() };
                    owner.enter_retry_wait_granted((&front, grant), cause, NOTICE_START - 25_000)
                })
                .await?
                .expect("first handoff entered retry wait");
            Err("NotSent(\"retry_wait\")".into())
        })
    });
    let (pass, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let drive = Arc::new(Drive {
        notice: None,
        mailbox: mailbox.clone(),
        channel,
        handoff: send,
        settled: Some(Arc::new(move || {
            pass.send(()).unwrap();
            Box::pin(async {})
        })),
    });
    let idle = Arc::downgrade(&drive);
    wake(drive);
    await_within(passes.recv(), WAIT_CAP).await.unwrap();
    loop {
        await_within(passes.recv(), WAIT_CAP).await.unwrap();
        if test_clock::now(channel).unwrap() >= NOTICE_START + 5_000 {
            break;
        }
    }
    let held = await_within(snapshot(&mailbox), WAIT_CAP).await;
    assert_eq!(held["items"].as_array().unwrap().len(), 1, "{held}");
    assert!(!held_watch::armed(channel));

    ready.store(true, Ordering::SeqCst);
    assert_eq!(
        await_within(sends.recv(), Duration::from_secs(10))
            .await
            .as_deref(),
        Some("input 0")
    );
    assert_eq!(await_within(passes.recv(), WAIT_CAP).await, Some(()));
    assert_eq!(await_within(passes.recv(), WAIT_CAP).await, None);
    let after = await_within(snapshot(&mailbox), WAIT_CAP).await;
    assert_eq!(after["items"], json!([]), "{after}");
    assert!(after["head_injection"].is_null(), "{after}");
    assert!(
        idle.upgrade().is_none(),
        "the empty queue released its drive"
    );
    assert!(sends.try_recv().is_err(), "the original was submitted once");
}

/// A wake rechecks each held front before the autonomous timer could fire.
#[tokio::test(start_paused = true)]
async fn an_external_wake_rechecks_a_held_front_before_the_timer() {
    let _root = TestRuntimeRootGuard::new();
    let registry = ChannelMailboxRegistry::default();
    for (channel, reason) in [
        (7_272_704, MODAL),
        (7_272_714, "ScreenUnread"),
        (7_272_724, "CopyMode"),
        (7_272_734, "PaneUnavailable"),
        (7_272_744, "LockContended"),
    ] {
        let mailbox = owner(&registry, channel, 1).await;
        let (calls, handed) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let held = Arc::new(Mutex::new(None));
        let c = calls.clone();
        let answer = move |_: &str| match c.fetch_add(1, Ordering::SeqCst) {
            0 => Completion::Held(reason.into()),
            _ => Completion::Submitted,
        };
        let (n, h, m) = (handed.clone(), held.clone(), mailbox.clone());
        let before = move |_: &Front| {
            let (n, h, m) = (n.clone(), h.clone(), m.clone());
            Box::pin(async move {
                if n.fetch_add(1, Ordering::SeqCst) == 1 {
                    *h.lock().unwrap() = Some(snapshot(&m).await);
                }
            }) as Pin<Box<dyn Future<Output = ()> + Send>>
        };
        let drive = Arc::new(Drive {
            notice: None,
            mailbox: mailbox.clone(),
            channel,
            handoff: handoff(mailbox.clone(), channel, before, answer),
            settled: None,
        });
        wake(drive.clone());
        while calls.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
            std::thread::sleep(Duration::from_millis(2));
        }
        tokio::time::advance(Duration::from_millis(100)).await;
        assert_eq!(handed.load(Ordering::SeqCst), 1, "{reason}: time alone");
        wake(drive);
        for _ in 0..2_000 {
            if snapshot(&mailbox).await["items"] == json!([]) {
                break;
            }
            tokio::task::yield_now().await;
            std::thread::sleep(Duration::from_millis(2));
        }
        let after = snapshot(&mailbox).await;
        assert_eq!(handed.load(Ordering::SeqCst), 2, "{reason}: {after}");
        assert_eq!(calls.load(Ordering::SeqCst), 2, "{reason}: {after}");
        assert_eq!(after["items"], json!([]), "{reason} delivered: {after}");
        assert_eq!(after["retained_inputs"], json!([]), "{reason}: {after}");
        let between = held.lock().unwrap().clone().unwrap();
        assert_eq!(
            between["retained_inputs"],
            json!([]),
            "{reason} held, not retained: {between}"
        );
        assert_eq!(
            between["items"][0]["text"], "input 0",
            "{reason}: {between}"
        );
    }
}

/// Sleeps until `ms` after `start` on the channel's pinned owner clock.
async fn at(channel: u64, start: u64, ms: u64) {
    let now = test_clock::now(channel).unwrap();
    tokio::time::sleep(Duration::from_millis((start + ms).saturating_sub(now))).await;
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn idle_observer_retry_exhaustion_releases_the_front_and_owes_notice() {
    let _root = TestRuntimeRootGuard::with_isolated_config();
    let registry = ChannelMailboxRegistry::default();
    let channel = 7_272_799;
    let mailbox = owner(&registry, channel, 1).await;
    let mut next = original(channel, 1);
    next.author_id += 1;
    admit(&mailbox, &next, AdmissionTicket::new()).await;
    test_clock::pin(channel, NOTICE_START);
    let claimed = mailbox.clone();
    let (handed, mut seen) = tokio::sync::mpsc::unbounded_channel();
    let handoff: Handoff = Arc::new(move |front| {
        let (mailbox, handed) = (claimed.clone(), handed.clone());
        Box::pin(async move {
            let message = front.1.message_id;
            handed.send(message).unwrap();
            if message == original(channel, 0).message_id {
                let claim = claim_turn(&mailbox, message, &front);
                assert!(await_within(claim, WAIT_CAP).await?.is_some());
                return Err("NotSent(\"idle_unobserved\")".into());
            }
            Ok(())
        })
    });
    wake(Arc::new(Drive {
        mailbox: mailbox.clone(),
        channel,
        handoff,
        settled: None,
        notice: None,
    }));
    let expected = [original(channel, 0).message_id; 3];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    for message in expected.into_iter().chain([next.message_id]) {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert_eq!(await_within(seen.recv(), remaining).await, Some(message));
    }
    let after = await_within(snapshot(&mailbox), WAIT_CAP).await;
    assert_eq!(after["items"].as_array().unwrap().len(), 1);
    let retained = &after["retained_inputs"][0];
    assert_eq!(retained["disposition"], "known_not_sent", "{after}");
    assert_eq!(
        retained["notice"],
        json!({"kind":"retained_retry_required","enqueued":false})
    );
}

/// A person's screen pauses the front's delay clock, even across one failed watch read.
/// Consecutive failures restart the clock and retain the front unsent after ten minutes.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_front_held_behind_a_persons_screen_is_never_timed_by_its_watch() {
    use crate::services::claude_tui::busy_inject::Screen;
    let _root = TestRuntimeRootGuard::new();
    let registry = ChannelMailboxRegistry::default();
    let channel = 7_272_795;
    let _on = owner_input::force_pre_key_hold_for_test(channel);
    let mailbox = owner(&registry, channel, 1).await;
    test_clock::pin(channel, NOTICE_START);
    let reads = Arc::new(AtomicUsize::new(0));
    let lost = Arc::new(AtomicBool::new(false));
    let (seen, gone) = (reads.clone(), lost.clone());
    let answer = move |_: &str| {
        let unavailable = gone.load(Ordering::SeqCst);
        let (seen, gone) = (seen.clone(), gone.clone());
        let probe = move || match seen.fetch_add(1, Ordering::SeqCst) {
            _ if gone.load(Ordering::SeqCst) => Screen::Unknown,
            10 => Screen::Unknown,
            _ => Screen::Blocked,
        };
        held_watch::arm(channel, Box::new(probe));
        if unavailable {
            Completion::ReadinessHeld("idle_evidence_pending".into())
        } else {
            Completion::Held(MODAL.into())
        }
    };
    let before = |_: &Front| Box::pin(async {}) as Pin<Box<dyn Future<Output = ()> + Send>>;
    let drive = Arc::new(Drive {
        notice: None,
        mailbox: mailbox.clone(),
        channel,
        handoff: handoff(mailbox.clone(), channel, before, answer),
        settled: None,
    });
    wake(drive);
    at(channel, NOTICE_START, 1_200_000).await;
    let after = snapshot(&mailbox).await;
    assert!(
        reads.load(Ordering::SeqCst) > 500,
        "watched throughout: {after}"
    );
    assert_eq!(after["items"].as_array().map(Vec::len), Some(1), "{after}");
    assert!(after["readiness_holds"].is_null(), "untimed: {after}");
    assert_eq!(after["retained_inputs"], json!([]), "unretained: {after}");
    lost.store(true, Ordering::SeqCst);
    at(channel, NOTICE_START, 1_810_000).await;
    let after = snapshot(&mailbox).await;
    assert_eq!(after["items"], json!([]), "{after}");
    let kept = &after["retained_inputs"][0];
    assert_eq!(kept["disposition"], "known_not_sent", "capped: {after}");
}

type Answer = Pin<Box<dyn Future<Output = Result<Option<MessageId>, String>> + Send>>;

/// A delay notice sender that records each request and answers the `n`-th one from `answer`.
fn recorded(
    answer: impl Fn(usize) -> Answer + Send + Sync + 'static,
) -> (DelayNotice, Arc<Mutex<Vec<Request>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = calls.clone();
    let send: Sender = Arc::new(move |request| {
        let n = {
            let mut seen = seen.lock().unwrap();
            seen.push(request);
            seen.len() - 1
        };
        answer(n)
    });
    (DelayNotice::new(send), calls)
}

fn answered(answer: Result<Option<u64>, String>) -> Answer {
    Box::pin(async move { answer.map(|id| id.map(MessageId::new)) })
}

/// A drive whose granted front stays in its first leaf, the owner clock pinned at `start`.
async fn waiting_drive(
    registry: &ChannelMailboxRegistry,
    channel: u64,
    start: u64,
    notice: DelayNotice,
) -> (Arc<Drive>, ChannelMailboxHandle) {
    let mailbox = owner(registry, channel, 1).await;
    super::super::test_clock::pin(channel, start);
    let drive = Arc::new(Drive {
        mailbox: mailbox.clone(),
        channel,
        handoff: Arc::new(|_| Box::pin(std::future::pending::<Result<(), String>>())),
        settled: None,
        notice: Some(notice),
    });
    (drive, mailbox)
}

fn posts(calls: &Mutex<Vec<Request>>) -> Vec<String> {
    let calls = calls.lock().unwrap();
    let ids = calls.iter().filter_map(|request| match request {
        Request::Post { semantic_id, .. } => Some(semantic_id.clone()),
        Request::Patch { .. } => None,
    });
    ids.collect()
}

fn patches(calls: &Mutex<Vec<Request>>) -> Vec<u64> {
    let calls = calls.lock().unwrap();
    let ids = calls.iter().filter_map(|request| match request {
        Request::Patch { message, .. } => Some(*message),
        Request::Post { .. } => None,
    });
    ids.collect()
}

/// One reply at 30 s, one edit at 2 min on the owner's due during the leaf; passes, skips,
/// failures and a slow first post never repeat a stage or post twice.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn delay_notices_update_one_message_and_never_repeat_a_stage() {
    let _root = TestRuntimeRootGuard::new();
    let registry = ChannelMailboxRegistry::default();
    let start = NOTICE_START;

    // A cold leaf re-entered for an episode that began 10 s before this grant.
    let channel = 7_272_791;
    let _on = owner_input::force_pre_key_hold_for_test(channel);
    let (notice, calls) = recorded(|_| answered(Ok(Some(900))));
    let (drive, mailbox) = waiting_drive(&registry, channel, start, notice).await;
    let held = mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        let front = owner.front().ok_or("no front")?;
        owner.hold_readiness(&front, "idle_evidence_pending", start - 10_000)?;
        Ok(())
    });
    held.await.unwrap();
    wake(drive.clone());
    at(channel, start, 19_900).await;
    assert!(calls.lock().unwrap().is_empty());
    at(channel, start, 20_100).await;
    let episode = start - 10_000;
    assert_eq!(posts(&calls), [format!("{episode}:1")]);
    {
        let calls = calls.lock().unwrap();
        let Request::Post {
            reply_to, content, ..
        } = &calls[0]
        else {
            panic!("{calls:?}");
        };
        assert_eq!(*reply_to, Some(original(channel, 0).message_id));
        assert!(content.contains("맨 앞에서 기다리고"), "{content}");
        assert!(crate::services::discord::queue_io::retained_notice::is_non_turn(content));
    }
    at(channel, start, 110_100).await;
    assert_eq!(patches(&calls), [900]);
    {
        let calls = calls.lock().unwrap();
        let Request::Patch { content, .. } = &calls[1] else {
            panic!("{calls:?}");
        };
        assert!(
            content.contains("2분째") && content.contains("취소"),
            "{content}"
        );
        assert!(
            !content.contains("10분") && !content.contains("보관"),
            "{content}"
        );
    }
    for _ in 0..5 {
        wake(drive.clone());
    }
    at(channel, start, 1_200_000).await;
    assert_eq!(calls.lock().unwrap().len(), 2, "no stage twice");

    // The first post is slow: its retries are skipped in flight and stage 2 waits for its answer.
    let channel = 7_272_792;
    let _on = owner_input::force_pre_key_hold_for_test(channel);
    let (release, slow) = tokio::sync::oneshot::channel::<()>();
    let slow = Mutex::new(Some(slow));
    let (notice, calls) = recorded(move |n| match slow.lock().unwrap().take() {
        Some(slow) if n == 0 => Box::pin(async move {
            let _ = slow.await;
            Ok(Some(MessageId::new(901)))
        }) as Answer,
        _ => answered(Ok(None)),
    });
    let (mut drive, mailbox) = waiting_drive(&registry, channel, start, notice).await;
    Arc::get_mut(&mut drive).unwrap().handoff = Arc::new(move |front| {
        let mailbox = mailbox.clone();
        Box::pin(async move {
            mailbox
                .v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front))
                .await?;
            Err("NotSent(\"writer_boot_held\")".into())
        })
    });
    wake(drive);
    at(channel, start, 30_100).await;
    assert_eq!(posts(&calls).len(), 1);
    at(channel, start, 125_000).await;
    let first = format!("{start}:1");
    assert_eq!(
        posts(&calls),
        vec![first.clone(); 5],
        "one nonce, retried at 45/60/80/120 s"
    );
    assert!(
        patches(&calls).is_empty(),
        "stage 2 is not claimed while stage 1 is open"
    );
    release.send(()).unwrap();
    at(channel, start, 125_100).await;
    assert_eq!(
        patches(&calls),
        [901],
        "edited right after the first answer"
    );
    at(channel, start, 1_200_000).await;
    assert_eq!((posts(&calls).len(), patches(&calls).len()), (5, 1));

    // A failed post and a failed edit are each sent again, the same request, at their retry due.
    let channel = 7_272_793;
    let _on = owner_input::force_pre_key_hold_for_test(channel);
    let (notice, calls) = recorded(|n| match n {
        0 | 2 => answered(Err("transient".into())),
        _ => answered(Ok(Some(902))),
    });
    let (drive, _mailbox) = waiting_drive(&registry, channel, start, notice).await;
    wake(drive.clone());
    at(channel, start, 44_900).await;
    assert_eq!(posts(&calls).len(), 1);
    at(channel, start, 45_100).await;
    assert_eq!(posts(&calls), vec![format!("{start}:1"); 2]);
    at(channel, start, 134_900).await;
    assert_eq!(patches(&calls), [902]);
    at(channel, start, 135_100).await;
    assert_eq!(patches(&calls), [902, 902]);
    at(channel, start, 1_200_000).await;
    assert_eq!(calls.lock().unwrap().len(), 4);

    // A tick whose commit fails is tried again 5 s later, not at once for its past due.
    let channel = 7_272_794;
    let _on = owner_input::force_pre_key_hold_for_test(channel);
    let (notice, calls) = recorded(|_| answered(Ok(Some(903))));
    let (drive, mailbox) = waiting_drive(&registry, channel, start, notice).await;
    wake(drive.clone());
    at(channel, start, 29_000).await;
    use crate::services::turn_orchestrator::queued_head::v2::Fault;
    let fault = |fault: Fault| {
        mailbox.v2_request(move |slot| {
            slot.as_mut().ok_or("no owner")?.fault = fault;
            Ok(())
        })
    };
    fault(Fault::Before).await.unwrap();
    at(channel, start, 31_000).await;
    fault(Fault::None).await.unwrap();
    at(channel, start, 34_900).await;
    assert!(calls.lock().unwrap().is_empty(), "no retry before 5 s");
    at(channel, start, 35_100).await;
    assert_eq!(posts(&calls), [format!("{start}:1")]);
}
