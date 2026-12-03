//! A restarted owner keeps its front's retry wait: the drive grants nothing before the due, and
//! the deadline that pass arms is the wake that hands the front on.
use super::*;
use crate::services::discord::queue_io::input_owner::held_watch;
use crate::services::turn_orchestrator::RetryWaitCause;
use adk_test_support::test_support::wait::{WAIT_CAP, await_within};

/// #8458: re-judging one hold, whatever detail its error carries, logs once and keeps the watch
/// it has, whose end hands on to the newest probe; a watch already gone takes the next probe, and
/// A→B→A or a new original is a new hold.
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
    let attempt = AtomicUsize::new(0);
    let handoff: Handoff = Arc::new(move |front| {
        let probe = attempt.fetch_add(1, Ordering::Relaxed);
        let (index, reason) = holds[probe];
        let (mailbox, read) = (held_mailbox.clone(), read.clone());
        // Every refusal leaves its pane's probe, as the real handoff does; each read ends its watch.
        held_watch::arm(
            channel,
            Box::new(move || {
                let _ = read.send(probe);
                Screen::Gone
            }),
        );
        Box::pin(async move {
            assert_eq!(front.1.message_id, original(channel, index).message_id);
            let held = mailbox.v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front));
            await_within(held, WAIT_CAP).await.unwrap();
            Err(format!("NotSent({reason:?})"))
        })
    });
    let (pass, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let drive = Arc::new(Drive {
        mailbox: mailbox.clone(),
        channel,
        handoff,
        settled: Some(Arc::new(move || {
            pass.send(()).unwrap();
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
        wake(drive.clone());
        await_within(passes.recv(), WAIT_CAP).await.unwrap();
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

/// Sleeps until `ms` after `start` on the channel's pinned owner clock.
async fn at(channel: u64, start: u64, ms: u64) {
    let now = test_clock::now(channel).unwrap();
    tokio::time::sleep(Duration::from_millis((start + ms).saturating_sub(now))).await;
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
        let (seen, gone) = (seen.clone(), gone.clone());
        let probe = move || match seen.fetch_add(1, Ordering::SeqCst) {
            _ if gone.load(Ordering::SeqCst) => Screen::Unknown,
            10 => Screen::Unknown,
            _ => Screen::Blocked,
        };
        held_watch::arm(channel, Box::new(probe));
        Completion::Held(MODAL.into())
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
