//! A restarted owner keeps its front's retry wait: the drive grants nothing before the due, and
//! the deadline that pass arms is the wake that hands the front on.
use super::*;
use crate::services::discord::queue_io::input_owner::held_watch;
use crate::services::turn_orchestrator::RetryWaitCause;
use adk_test_support::test_support::wait::{WAIT_CAP, await_within};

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

/// A front held behind a person's screen stops its delay clock: twenty minutes of its watch's
/// `Blocked` reads, one failed read among them, neither restart nor cap it. Only failed reads in a
/// row reopen it, and ten minutes on they retain the front unsent.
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
