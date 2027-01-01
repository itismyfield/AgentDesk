use super::*;
use crate::domain::ids::MessageId;
use crate::services::chat::queue::input_owner::delay_notice::{
    DelayNotice, Request, SendFailure, Sender,
};
use crate::services::chat::queue::input_owner::held_watch;
use crate::services::turn_orchestrator::RetryWaitCause;
use adk_test_support::test_support::wait::{WAIT_CAP, await_within, poll_within};
use std::pin::Pin;
use std::sync::atomic::AtomicBool;

#[tokio::test(start_paused = true)]
async fn repeated_wakes_of_one_typed_hold_warn_and_arm_once_until_its_hold_changes() {
    use crate::domain::ids::MessageId;
    use crate::domain::provider::ProviderKind;
    use crate::services::turn_orchestrator::QueuePersistenceContext;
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
        (0, Cause::Modal, "Modal: /tmp/pane-a nonce 1"),
        (0, Cause::Modal, "Modal: /tmp/pane-b nonce 2"),
        (0, Cause::Modal, "Modal: /tmp/pane-c nonce 3"),
        (0, Cause::Modal, "Modal: /tmp/pane-d nonce 4"),
        (0, Cause::Modal, "Modal: /tmp/pane-e nonce 5"),
        (0, Cause::Modal, "Modal: /tmp/pane-f nonce 6"),
        (0, Cause::ComposerUnread, "ScreenUnread"),
        (0, Cause::Modal, MODAL),
        (1, Cause::Modal, MODAL),
    ];
    let (read, mut reads) = tokio::sync::mpsc::unbounded_channel();
    let held_mailbox = mailbox.clone();
    let step = Arc::new(AtomicUsize::new(0));
    let scripted = step.clone();
    let last_armed = AtomicUsize::new(usize::MAX);
    let handoff: Handoff = Arc::new(move |front| {
        let probe = scripted.load(Ordering::Relaxed);
        let (index, cause, reason) = holds[probe];
        let (mailbox, read) = (held_mailbox.clone(), read.clone());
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
            Err(Failure::veto(NoKey::new(cause, reason)))
        })
    });
    let (pass, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let passed = step.clone();
    let drive = Arc::new(Drive {
        shutdown: None,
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
            held_watch::advance_to_next_look(channel).await;
            let first = reads.try_recv().ok();
            assert_eq!(first, Some(0), "the same hold keeps its first watch");
            held_watch::advance_to_next_look(channel).await;
            let spare = reads.try_recv().ok();
            assert_eq!(
                spare,
                Some(4),
                "the ended watch hands on to the newest probe"
            );
            assert!(!held_watch::has_watch(channel));
        }
        if index == 5 {
            held_watch::advance_to_next_look(channel).await;
            let next = reads.try_recv().ok();
            assert_eq!(
                next,
                Some(5),
                "an ended watch takes the repeated hold's probe"
            );
        }
    }
    assert_eq!(after_each_wake, [1, 1, 1, 1, 1, 1, 2, 3, 4]);
}

#[tokio::test(start_paused = true)]
async fn pending_retry_replaces_the_output_not_ready_probe_for_the_same_front() {
    deliver_after_readiness_change(7_272_830, true).await;
}

async fn deliver_after_readiness_change(channel: u64, pending: bool) {
    use crate::services::claude_tui::busy_inject::Screen;

    let _root = TestRuntimeRootGuard::with_isolated_config();
    let registry = ChannelMailboxRegistry::default();
    let mailbox = await_within(owner(&registry, channel, 1), WAIT_CAP).await;
    test_clock::pin(channel, NOTICE_START);
    let (sent, mut sends) = tokio::sync::mpsc::unbounded_channel();
    let submit = handoff(
        mailbox.clone(),
        channel,
        |_| Box::pin(async {}),
        move |frame| {
            sent.send(frame.to_owned()).unwrap();
            Completion::Submitted
        },
    );
    let actor = mailbox.clone();
    let changed = Arc::new(AtomicBool::new(false));
    let recovering = changed.clone();
    let ready = Arc::new(AtomicBool::new(false));
    let (settled, mut passes) = pass_signals();
    let drive = Arc::new(Drive {
        shutdown: None,
        mailbox: mailbox.clone(),
        channel,
        settled: Some(settled),
        notice: None,
        handoff: Arc::new(move |front| {
            if ready.load(Ordering::SeqCst) {
                return submit(front);
            }
            let actor = actor.clone();
            let ready = ready.clone();
            let changed = recovering.load(Ordering::SeqCst);
            Box::pin(async move {
                let message = front.1.message_id;
                if !changed || !pending {
                    actor
                        .v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front))
                        .await?;
                    if !changed {
                        held_watch::arm(channel, Box::new(|| Screen::Blocked));
                        return Err(Failure::output_not_ready());
                    }
                    held_watch::arm(
                        channel,
                        Box::new(move || {
                            ready.store(true, Ordering::SeqCst);
                            Screen::Ready
                        }),
                    );
                    return Err(Failure::dead_bound_recovery("session transition busy"));
                }
                let claim = claim_turn(&actor, message, &front)
                    .await?
                    .expect("the same front is claimed");
                let number = claim.number();
                let pending = RetryWaitCause::PendingUnproven {
                    nonce: "pending".into(),
                };
                let cause = Cause::from(&pending);
                let wire = pending.refusal("new execution still needs evidence");
                let now = wall_ms(channel);
                let seq = actor
                    .v2_request(move |slot| {
                        slot.as_mut().unwrap().enter_retry_wait_claimed(
                            (&front, number),
                            pending,
                            now,
                        )
                    })
                    .await?
                    .expect("the exact wait is armed");
                held_watch::arm(
                    channel,
                    Box::new(move || {
                        let released = actor.v2_request(move |slot| {
                            slot.as_mut().unwrap().release_retry_wait(message, seq)
                        });
                        if tokio::runtime::Handle::current()
                            .block_on(released)
                            .unwrap()
                        {
                            ready.store(true, Ordering::SeqCst);
                            Screen::Ready
                        } else {
                            Screen::Blocked
                        }
                    }),
                );
                Err(Failure::before_key(NoKey::new(cause, wire)))
            })
        }),
    });

    wake(drive.clone());
    await_within(passes.recv(), WAIT_CAP).await.unwrap();
    assert!(sends.try_recv().is_err());
    assert_eq!(snapshot(&mailbox).await["items"][0]["text"], "input 0");
    changed.store(true, Ordering::SeqCst);
    wake(drive);
    assert_eq!(
        await_within(sends.recv(), WAIT_CAP).await.as_deref(),
        Some("input 0")
    );
    assert_eq!(await_within(sends.recv(), WAIT_CAP).await, None);
    let done = snapshot(&mailbox).await;
    assert_eq!(done["items"], json!([]));
    assert_eq!(done["retained_inputs"], json!([]));
}

#[tokio::test(start_paused = true)]
async fn a_restored_retry_wait_grants_nothing_until_its_armed_due_wakes_the_drive() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 7_272_831;
    test_clock::pin(channel, NOTICE_START);
    {
        let registry = ChannelMailboxRegistry::default();
        let mailbox = owner(&registry, channel, 1).await;
        let entered = mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            let front = owner.front().ok_or("no front")?;
            assert!(owner.grant_front(&front)?);
            let front = owner
                .claim_turn(front.1.message_id, &front)
                .ok_or("no claim")?;
            let number = owner.claim_number();
            let cause = RetryWaitCause::PendingUnstarted { nonce: "n".into() };
            owner.enter_retry_wait_claimed((&front, number), cause, NOTICE_START - 25_000)
        });
        assert!(entered.await.unwrap().is_some());
    }
    let path = crate::services::chat::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join(format!("claude/input-owner-drive/{channel}.json"));
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(crate::domain::ids::ChannelId::new(channel));
    let at = ("claude", channel, wall_ms(channel));
    let queue = (path, "input-owner".to_string());
    crate::services::chat::queue::input_owner::recovery::recover_owner(&mailbox, queue, None, at)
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
        shutdown: None,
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
    await_within(passes.recv(), Duration::from_secs(15))
        .await
        .unwrap();
    assert_eq!(handed.load(Ordering::SeqCst), 1, "the armed due woke it");
}

#[tokio::test(start_paused = true)]
async fn held_front_rechecks_without_wake_or_arm() {
    let _root = TestRuntimeRootGuard::with_isolated_config();
    let registry = ChannelMailboxRegistry::default();
    let channel = 7_272_794;
    let mailbox = await_within(owner(&registry, channel, 1), WAIT_CAP).await;
    let ready = Arc::new(AtomicBool::new(false));
    let (sent, mut sends) = tokio::sync::mpsc::unbounded_channel();
    let submit = handoff(
        mailbox.clone(),
        channel,
        |_| Box::pin(async {}),
        move |frame| {
            sent.send(frame.to_owned()).unwrap();
            Completion::Submitted
        },
    );
    let writer_ready = ready.clone();
    let actor = mailbox.clone();
    let handoff: Handoff = Arc::new(move |front| {
        if writer_ready.load(Ordering::SeqCst) {
            return submit(front);
        }
        let actor = actor.clone();
        Box::pin(async move {
            claim_turn(&actor, front.1.message_id, &front)
                .await?
                .expect("writer readiness is checked after the claim");
            actor
                .v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front))
                .await?;
            Err(Failure::veto(NoKey::new(
                Cause::WriterBoot,
                "writer_boot_held",
            )))
        })
    });
    let (pass, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let drive = Arc::new(Drive {
        shutdown: None,
        notice: None,
        mailbox: mailbox.clone(),
        channel,
        handoff,
        settled: Some(Arc::new(move || {
            let _ = pass.send(());
            Box::pin(async {})
        })),
    });
    let idle = Arc::downgrade(&drive);
    wake(drive);
    assert_eq!(await_within(passes.recv(), WAIT_CAP).await, Some(()));
    let held = await_within(snapshot(&mailbox), WAIT_CAP).await;
    assert_eq!(held["items"].as_array().unwrap().len(), 1, "{held}");
    assert!(!held_watch::has_watch(channel));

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
                return Err(Failure::veto(NoKey::new(
                    Cause::IdleUnobserved,
                    "idle_unobserved",
                )));
            }
            Ok(())
        })
    });
    wake(Arc::new(Drive {
        shutdown: None,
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

fn pass_signals() -> (Settled, tokio::sync::mpsc::UnboundedReceiver<()>) {
    let (pass, passes) = tokio::sync::mpsc::unbounded_channel();
    let settled: Settled = Arc::new(move || {
        let _ = pass.send(());
        Box::pin(async {})
    });
    (settled, passes)
}

#[test]
fn card_wait_restarts_the_held_input_warning_clock_pg() {
    use crate::services::chat::button_cards::fixtures::with_desk;
    use crate::services::session_host::HostKind;

    let channel = 86_039_108;
    let thread = (channel, Some(86_039_109));
    with_desk(HostKind::HerdrCore, thread, false, async |desk| {
        desk.folder().await;
        let card = desk.shown(1).await;
        desk.restart(|_| {}).await;
        let card = desk.renewed(1, &card).await;
        let log = tempfile::NamedTempFile::new().unwrap();
        crate::logging::test_capture::pin_callsite_interest();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_writer(log.reopen().unwrap())
            .finish();
        let _capture = tracing::subscriber::set_default(subscriber);
        let registry = ChannelMailboxRegistry::default();
        let mailbox = owner(&registry, channel, 1).await;
        let (settled, mut passes) = pass_signals();
        let drive = Arc::new(Drive {
            shutdown: None,
            channel,
            mailbox: mailbox.clone(),
            notice: Some(DelayNotice::Discord(desk.rig.shared.clone())),
            settled: Some(settled),
            handoff: Arc::new(move |front| {
                let actor = mailbox.clone();
                Box::pin(async move {
                    actor
                        .v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front))
                        .await?;
                    Err(Failure::veto(NoKey::new(
                        Cause::PaneUnavailable,
                        "pane unavailable",
                    )))
                })
            }),
        });
        let mut check = async |seconds, expected: usize| {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(seconds)).await;
            tokio::time::resume();
            for _ in 0..2 {
                wake(drive.clone());
                await_within(passes.recv(), WAIT_CAP).await.unwrap();
            }
            let events = std::fs::read_to_string(log.path()).unwrap();
            assert_eq!(
                events.matches("owner front held for 120 seconds").count(),
                expected
            );
        };
        check(0, 0).await;
        check(121, 0).await;
        assert!(desk.press(1, &card, 1).await);
        desk.closed_with(1, "거절").await;
        check(0, 0).await;
        check(110, 0).await;
        check(11, 1).await;
        check(121, 1).await;
    });
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_front_held_behind_a_persons_screen_is_never_timed_by_its_watch() {
    use crate::services::claude_tui::busy_inject::Screen;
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
            Completion::ReadinessHeld(NoKey::new(Cause::ComposerUnread, "ScreenUnread"))
        } else {
            Completion::Held(NoKey::new(Cause::Modal, MODAL))
        }
    };
    let before = |_: &Front| Box::pin(async {}) as Pin<Box<dyn Future<Output = ()> + Send>>;
    let (settled, mut passes) = pass_signals();
    let drive = Arc::new(Drive {
        shutdown: None,
        notice: None,
        mailbox: mailbox.clone(),
        channel,
        handoff: handoff(mailbox.clone(), channel, before, answer),
        settled: Some(settled),
    });
    wake(drive);
    await_within(passes.recv(), WAIT_CAP)
        .await
        .expect("modal held");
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
    at(channel, NOTICE_START, 1_800_000).await;
    await_within(async { while passes.recv().await.is_some() {} }, WAIT_CAP).await;
    assert!(wall_ms(channel) <= NOTICE_START + 1_810_000);
    let after = snapshot(&mailbox).await;
    assert_eq!(after["items"], json!([]), "{after}");
    let kept = &after["retained_inputs"][0];
    assert_eq!(kept["disposition"], "known_not_sent", "capped: {after}");
}

#[tokio::test(start_paused = true)]
async fn a_front_behind_an_unreadable_screen_is_handed_on_again() {
    use crate::services::claude_tui::busy_inject::Screen;
    let _root = TestRuntimeRootGuard::with_isolated_config();
    let registry = ChannelMailboxRegistry::default();
    for (channel, screen) in [(7_272_841, Screen::Unknown), (7_272_851, Screen::Blocked)] {
        let mailbox = await_within(owner(&registry, channel, 1), WAIT_CAP).await;
        let attempts = AtomicUsize::new(0);
        let (sent, mut sends) = tokio::sync::mpsc::unbounded_channel();
        let watched = Arc::new(std::sync::OnceLock::<std::sync::Weak<Drive>>::new());
        let from_handoff = watched.clone();
        let answer = move |frame: &str| {
            if attempts.fetch_add(1, Ordering::SeqCst) > 0 {
                sent.send(frame.to_owned()).unwrap();
                return Completion::Submitted;
            }
            held_watch::arm(channel, Box::new(move || screen));
            arm_deadline(from_handoff.get().unwrap().upgrade().unwrap());
            Completion::Held(NoKey::new(Cause::ComposerUnread, "ScreenUnread"))
        };
        let drive = Arc::new(Drive {
            shutdown: None,
            notice: None,
            mailbox: mailbox.clone(),
            channel,
            handoff: handoff(mailbox.clone(), channel, |_| Box::pin(async {}), answer),
            settled: None,
        });
        assert!(watched.set(Arc::downgrade(&drive)).is_ok());
        wake(drive);
        let resent = await_within(sends.recv(), Duration::from_secs(10)).await;
        assert_eq!(resent.as_deref(), Some("input 0"), "{screen:?}");
        let after = await_within(settled(&mailbox), WAIT_CAP).await;
        assert_eq!(after["items"], json!([]), "{after}");
        assert!(
            sends.try_recv().is_err(),
            "duplicate submission: {screen:?}"
        );
    }
}

type Answer = Pin<Box<dyn Future<Output = Result<Option<MessageId>, SendFailure>> + Send>>;

fn recorded(
    answer: impl Fn(usize) -> Answer + Send + Sync + 'static,
) -> (DelayNotice, Arc<Mutex<Vec<Request>>>) {
    recorded_with(None, answer)
}

fn recorded_with(
    pool: Option<sqlx::PgPool>,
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
    let source = pool.map(|pool| (pool, crate::domain::provider::ProviderKind::Claude));
    (DelayNotice::Recorded(send, source), calls)
}

fn answered(answer: Result<Option<u64>, String>) -> Answer {
    Box::pin(async move {
        answer
            .map(|id| id.map(MessageId::new))
            .map_err(|_| SendFailure::Other)
    })
}

async fn waiting_drive(
    registry: &ChannelMailboxRegistry,
    channel: u64,
    start: u64,
    notice: DelayNotice,
) -> (Arc<Drive>, ChannelMailboxHandle) {
    let mailbox = owner(registry, channel, 1).await;
    super::super::test_clock::pin(channel, start);
    let drive = Arc::new(Drive {
        shutdown: None,
        mailbox: mailbox.clone(),
        channel,
        handoff: Arc::new(|_| Box::pin(std::future::pending::<Result<(), Failure>>())),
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

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn delay_notices_update_one_message_and_never_repeat_a_stage() {
    let registry = ChannelMailboxRegistry::default();
    let start = NOTICE_START;

    let wait = "준비되면 자동으로 전달해요.";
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
            reply_to,
            title,
            content,
            ..
        } = &calls[0]
        else {
            panic!("{calls:?}");
        };
        assert_eq!(*reply_to, Some(original(channel, 0).message_id));
        assert_eq!(*title, "전달 대기");
        assert!(content.contains("전달하지 못했어요"), "{content}");
        assert!(content.contains(wait), "{content}");
        assert!(crate::services::chat::queue::retained_notice::is_non_turn(
            content
        ));
    }
    at(channel, start, 110_100).await;
    assert_eq!(patches(&calls), [900]);
    {
        let calls = calls.lock().unwrap();
        let Request::Patch { title, content, .. } = &calls[1] else {
            panic!("{calls:?}");
        };
        assert!(
            *title == "전달 대기" && content.contains("2분째") && content.contains("취소"),
            "{content}"
        );
        assert!(content.contains(wait), "{content}");
        assert!(
            !content.contains("10분") && !content.contains("보관"),
            "{content}"
        );
    }
    for _ in 0..5 {
        wake(drive.clone());
    }
    at(channel, start, 1_200_000).await;
    assert_eq!(posts(&calls), [format!("{episode}:1")]);
    assert_eq!(patches(&calls), [900]);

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
    let (drive, _mailbox) = waiting_drive(&registry, channel, start, notice).await;
    wake(drive.clone());
    at(channel, start, 30_100).await;
    assert_eq!(posts(&calls), [format!("{start}:1")]);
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
    assert_eq!(posts(&calls), vec![first; 5]);
    assert_eq!(patches(&calls), [901]);

    let channel = 7_272_793;
    let _on = owner_input::force_pre_key_hold_for_test(channel);
    let (notice, calls) = recorded(|n| match n {
        0 | 2 => answered(Err("transient".into())),
        _ => answered(Ok(Some(902))),
    });
    let (drive, _mailbox) = waiting_drive(&registry, channel, start, notice).await;
    wake(drive.clone());
    at(channel, start, 44_900).await;
    assert_eq!(posts(&calls), [format!("{start}:1")]);
    at(channel, start, 45_100).await;
    assert_eq!(posts(&calls), vec![format!("{start}:1"); 2]);
    at(channel, start, 134_900).await;
    assert_eq!(patches(&calls), [902]);
    at(channel, start, 135_100).await;
    assert_eq!(patches(&calls), [902, 902]);
    at(channel, start, 1_200_000).await;
    assert_eq!(posts(&calls), vec![format!("{start}:1"); 2]);
    assert_eq!(patches(&calls), [902, 902]);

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

#[tokio::test(start_paused = true)]
async fn i9101_dead_bound_recovery_replaces_the_output_readiness_probe() {
    deliver_after_readiness_change(7_291_101, false).await;
}

#[tokio::test(start_paused = true)]
async fn input_owner_retries_momentary_refusals_silently_and_delivers_once() {
    let _root = TestRuntimeRootGuard::with_isolated_config();
    let registry = ChannelMailboxRegistry::default();
    for (channel, cause, reason) in [
        (7_292_841, Cause::WriterBusy, "LockContended"),
        (
            7_292_842,
            Cause::SourceAuthorityBusy,
            "source_authority_busy",
        ),
        (7_292_843, Cause::TurnChanged, "TurnChanged"),
    ] {
        let _on = owner_input::force_pre_key_hold_for_test(channel);
        let mailbox = owner(&registry, channel, 1).await;
        test_clock::pin(channel, NOTICE_START);
        let (notice, calls) = recorded(|_| answered(Ok(Some(9284))));
        let ready = Arc::new(AtomicBool::new(false));
        let writable = ready.clone();
        let refused = Arc::new(AtomicBool::new(false));
        let held = refused.clone();
        let (sent, mut submissions) = tokio::sync::mpsc::unbounded_channel();
        let answer = move |frame: &str| {
            if writable.load(Ordering::SeqCst) {
                sent.send(frame.to_owned()).unwrap();
                return Completion::Submitted;
            }
            held.store(true, Ordering::SeqCst);
            Completion::Held(NoKey::new(cause, reason))
        };
        let (settled, mut passes) = pass_signals();
        let drive = Arc::new(Drive {
            shutdown: None,
            notice: Some(notice),
            mailbox: mailbox.clone(),
            channel,
            handoff: handoff(mailbox.clone(), channel, |_| Box::pin(async {}), answer),
            settled: Some(settled),
        });
        wake(drive.clone());
        await_within(passes.recv(), Duration::from_millis(100))
            .await
            .unwrap();
        assert!(refused.load(Ordering::SeqCst), "{reason}");
        assert!(submissions.try_recv().is_err());
        ready.store(true, Ordering::SeqCst);
        wake(drive);
        await_within(passes.recv(), WAIT_CAP).await.unwrap();
        assert_eq!(submissions.try_recv().as_deref(), Ok("input 0"), "{reason}");
        at(channel, NOTICE_START, 125_000).await;
        let after = snapshot(&mailbox).await;
        assert_eq!(after["items"], json!([]), "{reason}: {after}");
        assert!(after["head_injection"].is_null(), "{reason}: {after}");
        assert!(
            submissions.try_recv().is_err(),
            "{reason}: duplicate submission"
        );
        let requests = calls.lock().unwrap();
        assert!(requests.is_empty(), "{reason}: {requests:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_source_owner_change_rechecks_the_original_after_parent_finishes() {
    use crate::domain::ids::{ChannelId, UserId};
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::shared_state::ChannelOwners;
    use crate::services::provider::CancelToken;
    use crate::services::tui_input::human_frame::history::v2::scoped_channel_ticket;
    use crate::services::turn_orchestrator::native_settlement::{
        AttemptPhase, boot::ActivationRoot,
    };
    use crate::services::turn_orchestrator::{QueuePersistenceContext, TokenFinish, v2_queue};

    let root = TestRuntimeRootGuard::with_isolated_config();
    let base = root.path().canonicalize().unwrap();
    let singleton = adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
    let channel = crate::test_support::synthetic_channel_id();
    let _screen =
        crate::config::session_hosts::screen_test_support::Screen::new([(channel, "claude")]);
    let id = ChannelId::new(channel);
    let persistence =
        QueuePersistenceContext::new(&ProviderKind::Claude, "native-owner-recheck", None);
    let queue = v2_queue(&persistence, id).unwrap();
    let active = ActivationRoot::activate(&singleton, &base, &queue.1).unwrap();
    let owners = ChannelOwners::new(active).unwrap();
    let native = owners.channel(channel).await.unwrap();
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(id);
    mailbox.v2_ensure(queue.0, queue.1).await.unwrap();
    assert!(!owner_input::pre_key_hold_enabled(channel));
    let parent = Arc::new(CancelToken::new());
    let input = original(channel, 0);
    assert!(
        mailbox
            .try_start_turn(
                parent.clone(),
                UserId::new(7),
                MessageId::new(input.message_id - 1)
            )
            .await
    );
    assert!(matches!(
        admit(&mailbox, &input, AdmissionTicket::new()).await,
        super::super::super::admission::Admission::Accepted(_)
    ));

    let (checks, observed) = (Arc::new(Mutex::new(Vec::new())), mailbox.clone());
    let attempts = checks.clone();
    let (sent, mut sends) = tokio::sync::mpsc::unbounded_channel();
    let submit = handoff_through(
        Some(native.clone()),
        mailbox.clone(),
        channel,
        |_| Box::pin(async {}),
        move |frame| {
            let (_, ticket) = scoped_channel_ticket().unwrap();
            assert_eq!(ticket.channel_id, channel);
            assert_eq!(ticket.key.primary(), Some(input.message_id));
            assert_eq!(owner_input::key_attempted(), Some(false));
            let mut attempts = attempts.lock().unwrap();
            attempts.push(ticket.key.nonce().unwrap().to_owned());
            if attempts.len() == 1 {
                let finished = tokio::runtime::Handle::current().block_on(
                    observed.finish_turn_if_token(Some(parent.clone()), persistence.clone()),
                );
                assert!(matches!(finished, TokenFinish::Finished(_)));
                return Completion::NotSent(NoKey::new(
                    Cause::SourceAuthorityBusy,
                    "native source ownership changed",
                ));
            }
            assert_eq!(attempts.len(), 2);
            assert_ne!(attempts[0], attempts[1]);
            assert!(
                !tokio::runtime::Handle::current()
                    .block_on(observed.has_active_turn())
                    .unwrap()
            );
            sent.send(frame.to_owned()).unwrap();
            Completion::Submitted
        },
    );
    let (pass, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let queue_mailbox = mailbox.clone();
    let drive = Arc::new(Drive {
        shutdown: None,
        notice: None,
        mailbox: mailbox.clone(),
        channel,
        handoff: submit,
        settled: Some(Arc::new(move || {
            let (mailbox, pass) = (queue_mailbox.clone(), pass.clone());
            Box::pin(async move {
                let _ = pass.send(snapshot(&mailbox).await);
            })
        })),
    });
    wake(drive);
    let held = await_within(passes.recv(), WAIT_CAP).await.unwrap();
    assert_eq!(held["items"][0]["text"], "input 0", "{held}");
    assert!(held["head_injection"].is_null(), "{held}");
    assert_eq!(held["retained_inputs"], json!([]), "{held}");
    assert_eq!(
        await_within(sends.recv(), Duration::from_secs(10))
            .await
            .as_deref(),
        Some("input 0")
    );
    let after = await_within(passes.recv(), WAIT_CAP).await.unwrap();
    assert_eq!(after["items"], json!([]), "{after}");
    assert_eq!(
        after["retained_inputs"][0]["disposition"], "native_held",
        "{after}"
    );
    assert_eq!(await_within(passes.recv(), WAIT_CAP).await, None);
    assert!(sends.try_recv().is_err());
    assert_eq!(checks.lock().unwrap().len(), 2);
    let state = native.lock().await;
    let phases: Vec<_> = state
        .settlement()
        .attempts()
        .map(|(_, a)| &a.phase)
        .collect();
    assert_eq!(phases.len(), 2);
    assert_eq!(
        phases
            .iter()
            .filter(|phase| matches!(phase, AttemptPhase::NotSent { .. }))
            .count(),
        1
    );
    assert_eq!(
        phases.iter().filter(|phase| phase.may_have_sent()).count(),
        1
    );
}

async fn native_io_done(
    mailbox: &ChannelMailboxHandle,
    channel: u64,
    what: &str,
    done: impl Fn(&serde_json::Value) -> bool,
) {
    tokio::time::resume();
    let sample = async || {
        let now = snapshot(mailbox).await;
        let idle = !super::super::running_for_test(channel);
        (idle && done(&now)).then_some(()).ok_or(now.to_string())
    };
    let result = poll_within(sample, WAIT_CAP, what).await;
    tokio::time::pause();
    result.unwrap();
}

#[tokio::test(start_paused = true)]
async fn native_delivery_clears_its_posted_delay_notice_across_a_failed_edit_and_a_restart() {
    use crate::domain::ids::ChannelId;
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::queue::input_owner::recovery;
    use crate::services::chat::shared_state::ChannelOwners;
    use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
    use crate::services::turn_orchestrator::queued_head::v2_types::AttemptRef;
    use crate::services::turn_orchestrator::{QueuePersistenceContext, v2_channels, v2_queue};

    for (channel, answered_late) in [(7_292_851, false), (7_292_852, true)] {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let base = root.path().canonicalize().unwrap();
        let singleton =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
        let _on = owner_input::force_pre_key_hold_for_test(channel);
        let (provider, token) = (ProviderKind::Claude, "native-delay");
        let id = ChannelId::new(channel);
        let queue = v2_queue(&QueuePersistenceContext::new(&provider, token, None), id).unwrap();
        let active = ActivationRoot::activate(&singleton, &base, &queue.1).unwrap();
        let owners = ChannelOwners::new(active).unwrap();
        let native = owners.channel(channel).await.unwrap();
        let registry = ChannelMailboxRegistry::default();
        let mailbox = registry.handle(id);
        mailbox
            .v2_ensure(queue.0.clone(), queue.1.clone())
            .await
            .unwrap();
        let admitted = admit(&mailbox, &original(channel, 0), AdmissionTicket::new()).await;
        assert!(matches!(
            admitted,
            super::super::super::admission::Admission::Accepted(_)
        ));
        test_clock::pin(channel, NOTICE_START);

        let (release, posted) = tokio::sync::oneshot::channel::<()>();
        let posted = Mutex::new(Some(posted));
        let (notice, calls) = recorded(move |n| match n {
            0 => {
                let posted = posted.lock().unwrap().take().unwrap();
                Box::pin(async move {
                    let _ = posted.await;
                    Ok(Some(MessageId::new(9284)))
                }) as Answer
            }
            1 => answered(Err("transient".into())),
            _ => answered(Ok(Some(9284))),
        });
        let ready = Arc::new(AtomicBool::new(false));
        let writable = ready.clone();
        let refused = Arc::new(AtomicBool::new(false));
        let held = refused.clone();
        let (sent, mut submissions) = tokio::sync::mpsc::unbounded_channel();
        let answer = move |frame: &str| {
            if writable.load(Ordering::SeqCst) {
                sent.send(frame.to_owned()).unwrap();
                return Completion::Submitted;
            }
            held.store(true, Ordering::SeqCst);
            Completion::ReadinessHeld(NoKey::new(Cause::PaneUnavailable, "PaneUnavailable"))
        };
        let submit = handoff_through(
            Some(native),
            mailbox.clone(),
            channel,
            |_| Box::pin(async {}),
            answer,
        );
        let drive = |mailbox: &ChannelMailboxHandle| {
            Arc::new(Drive {
                shutdown: None,
                notice: Some(notice.clone()),
                mailbox: mailbox.clone(),
                channel,
                handoff: submit.clone(),
                settled: None,
            })
        };
        wake(drive(&mailbox));
        native_io_done(&mailbox, channel, "refused before any key", |_| {
            refused.load(Ordering::SeqCst)
        })
        .await;
        at(channel, NOTICE_START, 31_000).await;
        native_io_done(&mailbox, channel, "one delay notice", |_| {
            !posts(&calls).is_empty()
        })
        .await;
        assert_eq!(posts(&calls).len(), 1, "held at its writer: one notice");
        let mut release = Some(release);
        if !answered_late {
            release.take().unwrap().send(()).unwrap();
            native_io_done(&mailbox, channel, "notice answered", |now| {
                now["hold_notices"][0]["message_id"] == 9284
            })
            .await;
        }
        ready.store(true, Ordering::SeqCst);
        wake(drive(&mailbox));
        native_io_done(&mailbox, channel, "native custody", |now| {
            now["retained_inputs"][0]["disposition"] == "native_held"
        })
        .await;
        assert_eq!(submissions.try_recv().as_deref(), Ok("input 0"));
        tokio::time::sleep(Duration::from_secs(2)).await;
        let held = snapshot(&mailbox).await;
        assert_eq!(held["items"], json!([]), "{held}");
        assert!(patches(&calls).is_empty(), "delivery is not settled yet");

        let now = test_clock::now(channel).unwrap();
        let settled = mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            let state = owner.json()?;
            let input = &state["retained_inputs"][0]["input"];
            let key: AttemptRef = serde_json::from_value(
                json!({"identity": input["identity"], "attempt": input["attempt"]}),
            )
            .map_err(|error| error.to_string())?;
            let originals = [key.identity.clone()];
            owner.settle_native(&key, &originals, now)
        });
        settled.await.unwrap();
        if let Some(release) = release {
            release.send(()).unwrap();
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(
            patches(&calls),
            [9284],
            "delivered but its delay notice still says it waits"
        );

        assert!(
            v2_channels(&provider, token).contains(&id),
            "boot recovers the owed edit"
        );
        let restarted = ChannelMailboxRegistry::default();
        let mailbox = restarted.handle(id);
        let now = test_clock::now(channel).unwrap();
        recovery::recover_owner(&mailbox, queue, None, ("claude", channel, now))
            .await
            .unwrap();
        wake(drive(&mailbox));
        at(channel, NOTICE_START, 1_200_000).await;
        assert_eq!(patches(&calls), [9284, 9284], "retried until it succeeds");
        assert_eq!(posts(&calls).len(), 1);
        {
            let calls = calls.lock().unwrap();
            let Some(Request::Patch { title, content, .. }) = calls.last() else {
                panic!("{calls:?}");
            };
            assert_eq!(*title, "입력 전달");
            assert!(content.contains("전달했어요"), "{content}");
            assert!(!content.contains("기다리"), "{content}");
        }
        assert!(submissions.try_recv().is_err(), "submitted once");
        assert!(!v2_channels(&provider, token).contains(&id));
    }
}

#[tokio::test(start_paused = true)]
async fn shutdown_between_grant_request_and_actor_turn_preserves_the_queue() {
    let _root = TestRuntimeRootGuard::with_isolated_config();
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    let channel = 7_272_812;
    let registry = ChannelMailboxRegistry::default();
    let mailbox = owner(&registry, channel, 2).await;
    let before = snapshot(&mailbox).await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (signals, delivered) = (shared.clone(), seen.clone());
    let first = original(channel, 0).message_id;
    let drive = Arc::new(Drive {
        shutdown: Some(shared.restart.grant_fence()),
        mailbox: mailbox.clone(),
        channel,
        handoff: handoff(
            mailbox.clone(),
            channel,
            move |front| {
                let (signals, delivered) = (signals.clone(), delivered.clone());
                let id = front.1.message_id;
                Box::pin(async move {
                    delivered.lock().unwrap().push(id);
                    if id == first {
                        signals.restart.legacy_sigterm();
                    }
                })
            },
            |_| Completion::Submitted,
        ),
        settled: None,
        notice: None,
    });
    let mut racing = Box::pin(grant(&drive, false, Pass::Wake));
    assert!(futures::poll!(racing.as_mut()).is_pending());
    shared.restart.legacy_deferred_begin();
    assert!(racing.await.is_none());
    assert_eq!(snapshot(&mailbox).await, before);
    assert!(
        !mailbox
            .v2_request(|slot| Ok(slot.as_ref().unwrap().front_outstanding()))
            .await
            .unwrap()
    );

    shared.restart.legacy_deferred_rollback();
    run_pass(drive, Pass::Wake).await;
    assert_eq!(*seen.lock().unwrap(), [first]);
    let after = snapshot(&mailbox).await;
    assert_eq!(after["items"].as_array().unwrap().len(), 1, "{after}");
    let remaining = original(channel, 1).message_id;
    assert_eq!(after["items"][0]["message_id"], remaining);
    assert!(after["head_injection"].is_null());

    let fresh = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    let restarted = owner(&ChannelMailboxRegistry::default(), channel, 0).await;
    let delivered = seen.clone();
    run_pass(
        Arc::new(Drive {
            shutdown: Some(fresh.restart.grant_fence()),
            mailbox: restarted.clone(),
            channel,
            handoff: handoff(
                restarted.clone(),
                channel,
                move |front| {
                    let id = front.1.message_id;
                    let delivered = delivered.clone();
                    Box::pin(async move {
                        delivered.lock().unwrap().push(id);
                    })
                },
                |_| Completion::Submitted,
            ),
            settled: None,
            notice: None,
        }),
        Pass::Wake,
    )
    .await;
    assert_eq!(*seen.lock().unwrap(), [first, remaining]);
    assert!(
        snapshot(&restarted).await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test(start_paused = true)]
async fn deferred_admission_rollback_wakes_parked_drive_but_sigterm_does_not() {
    let _root = TestRuntimeRootGuard::with_isolated_config();
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    let channel = 7_272_813;
    let mailbox = owner(&ChannelMailboxRegistry::default(), channel, 1).await;
    let (delivered, mut received) = tokio::sync::mpsc::unbounded_channel();
    let drive = Arc::new(Drive {
        shutdown: Some(shared.restart.grant_fence()),
        mailbox: mailbox.clone(),
        channel,
        handoff: handoff(
            mailbox.clone(),
            channel,
            move |front| {
                let delivered = delivered.clone();
                let message = front.1.message_id;
                Box::pin(async move {
                    delivered.send(message).unwrap();
                })
            },
            |_| Completion::Submitted,
        ),
        settled: None,
        notice: None,
    });
    shared.restart.legacy_deferred_begin();
    let lane = lane(channel, &mailbox);
    wake(drive.clone());
    poll_within(
        async || {
            lane.request()
                .as_ref()
                .is_some_and(|request| !request.changed)
                .then_some(())
                .ok_or_else(|| "drive has not taken its pass".into())
        },
        WAIT_CAP,
        "drive parked",
    )
    .await
    .unwrap();
    assert!(!lane.passing.load(Ordering::Relaxed));
    assert!(received.try_recv().is_err());
    let reopened = Instant::now();
    shared.restart.legacy_deferred_rollback();
    let message = await_within(received.recv(), WAIT_CAP).await.unwrap();
    assert_eq!(message, original(channel, 0).message_id);
    assert_eq!(Instant::now(), reopened, "rollback woke without a timer");
    assert!(
        settled(&mailbox).await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    shared.restart.legacy_sigterm();
    shared.restart.legacy_deferred_rollback();
    assert!(
        shutting_down(drive.shutdown.as_ref()),
        "hard shutdown cannot be reopened"
    );
    assert!(matches!(
        admit(&mailbox, &original(channel, 1), AdmissionTicket::new()).await,
        super::super::super::admission::Admission::Accepted(_)
    ));
    assert!(grant(&drive, false, Pass::Wake).await.is_none());
    assert_eq!(
        snapshot(&mailbox).await["items"][0]["message_id"],
        original(channel, 1).message_id
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_global_stop_outlasting_the_readiness_cap_keeps_the_front_and_resume_delivers_it_once() {
    let _root = TestRuntimeRootGuard::with_isolated_config();
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    let channel = 7_272_814;
    let _on = owner_input::force_pre_key_hold_for_test(channel);
    let mailbox = owner(&ChannelMailboxRegistry::default(), channel, 1).await;
    test_clock::pin(channel, NOTICE_START);
    let handed = Arc::new(AtomicUsize::new(0));
    let ready = Arc::new(AtomicBool::new(false));
    let (count, open) = (handed.clone(), ready.clone());
    let answer = move |_: &str| {
        count.fetch_add(1, Ordering::SeqCst);
        match open.load(Ordering::SeqCst) {
            true => Completion::Submitted,
            false => {
                Completion::ReadinessHeld(NoKey::new(Cause::PaneUnavailable, "PaneUnavailable"))
            }
        }
    };
    let before = |_: &Front| Box::pin(async {}) as Pin<Box<dyn Future<Output = ()> + Send>>;
    let (settled, mut passes) = pass_signals();
    wake(Arc::new(Drive {
        shutdown: Some(shared.restart.grant_fence()),
        mailbox: mailbox.clone(),
        channel,
        handoff: handoff(mailbox.clone(), channel, before, answer),
        settled: Some(settled),
        notice: None,
    }));
    await_within(passes.recv(), Duration::from_secs(5))
        .await
        .unwrap();
    let held = snapshot(&mailbox).await;
    assert!(!held["readiness_holds"].is_null(), "{held}");

    shared.restart.input_grants.set_stopped(true);
    let tried = handed.load(Ordering::SeqCst);
    ready.store(true, Ordering::SeqCst);
    at(channel, NOTICE_START, 3_600_000).await;
    let stopped = snapshot(&mailbox).await;
    assert_eq!(handed.load(Ordering::SeqCst), tried, "{stopped}");
    assert_eq!(stopped["items"].as_array().map(Vec::len), Some(1));

    shared.restart.input_grants.set_stopped(false);
    await_within(passes.recv(), Duration::from_secs(60))
        .await
        .unwrap();
    at(channel, NOTICE_START, 3_660_000).await;
    let after = snapshot(&mailbox).await;
    assert_eq!(after["items"], json!([]), "{after}");
    assert_eq!(after["retained_inputs"], json!([]), "{after}");
    assert_eq!(handed.load(Ordering::SeqCst), tried + 1);
}

#[tokio::test]
async fn a_completed_input_gets_no_delay_notice_pg() {
    use crate::db::turns::{TerminalOutcome, TurnReceipt, discord_turn_id, record_turn_receipt};
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let registry = ChannelMailboxRegistry::default();
    let (completed, waiting) = (7_272_781, 7_272_782);
    let turn_id = discord_turn_id(completed, original(completed, 0).message_id);
    let receipt = TurnReceipt {
        turn_id: &turn_id,
        channel_id: &completed.to_string(),
        agent_id: None,
        provider: "claude",
        session_key: None,
        started_at: None,
        consumed_origin_ids: &[],
        outcome: TerminalOutcome::Completed,
        confirmed_at: chrono::Utc::now(),
    };
    record_turn_receipt(&pool, &receipt).await.unwrap();
    let (notice, calls) = recorded_with(Some(pool.clone()), |_| answered(Ok(Some(904))));
    let mut forced = Vec::new();
    let mut completed_mailbox = None;
    for channel in [completed, waiting] {
        forced.push(owner_input::force_pre_key_hold_for_test(channel));
        let (drive, mailbox) =
            waiting_drive(&registry, channel, NOTICE_START, notice.clone()).await;
        let held = mailbox.v2_request(|slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            let front = owner.front().ok_or("no front")?;
            owner.hold_readiness(&front, "idle_evidence_pending", NOTICE_START - 90_000)?;
            Ok(())
        });
        held.await.unwrap();
        if channel == completed {
            completed_mailbox = Some(mailbox);
        }
        wake(drive);
    }
    let completed_mailbox = completed_mailbox.unwrap();
    poll_within(
        async || {
            let settled = completed_mailbox
                .v2_request(|slot| Ok(slot.as_ref().ok_or("no owner")?.hold_notice_due().is_none()))
                .await?;
            (settled && !calls.lock().unwrap().is_empty())
                .then_some(())
                .ok_or_else(|| {
                    "completed input still owes a notice or waiting input was not told".into()
                })
        },
        WAIT_CAP,
        "only the waiting input needs a notice",
    )
    .await
    .unwrap();
    pool.close().await;
    let retry = completed_mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            Ok(owner.claim_hold_notice(NOTICE_START + 180_000)?.is_some())
        })
        .await
        .unwrap();
    assert!(
        !retry,
        "a completed input must never request a later notice"
    );
    let told: Vec<_> = (calls.lock().unwrap().iter())
        .map(|request| match request {
            Request::Post { channel, .. } | Request::Patch { channel, .. } => *channel,
        })
        .collect();
    assert_eq!(told, [waiting]);
    db.drop().await;
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn only_confirmed_missing_replaces_bound_busy_notice_4888() {
    let registry = ChannelMailboxRegistry::default();
    let channel = 7_272_899;
    let _on = owner_input::force_pre_key_hold_for_test(channel);
    let start = NOTICE_START;
    let (notice, calls) = recorded(|n| match n {
        0 => answered(Ok(Some(9889))),
        1 => answered(Err("unconfirmed edit".into())),
        2 => Box::pin(async { Err(SendFailure::ConfirmedMissing) }),
        _ => answered(Ok(Some(9890))),
    });
    let (drive, mailbox) = waiting_drive(&registry, channel, start, notice).await;
    wake(drive.clone());
    at(channel, start, 120_100).await;
    assert_eq!(posts(&calls), [format!("{start}:1")]);
    assert_eq!(patches(&calls), [9889]);
    at(channel, start, 135_100).await;
    assert_eq!(posts(&calls), [format!("{start}:1")]);
    assert_eq!(patches(&calls), [9889, 9889]);
    at(channel, start, 155_100).await;
    assert_eq!(posts(&calls), [format!("{start}:1"), format!("{start}:2")]);
    assert_eq!(patches(&calls), [9889, 9889]);
    at(channel, start, 300_000).await;
    assert_eq!(posts(&calls), [format!("{start}:1"), format!("{start}:2")]);
    let kept = snapshot(&mailbox).await;
    assert_eq!(kept["hold_notices"][0]["message_id"], 9890);
}
