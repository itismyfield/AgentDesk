//! A restarted owner keeps its front's retry wait: the drive grants nothing before the due, and
//! the deadline that pass arms is the wake that hands the front on.
use super::*;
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

/// A first grant times its front: the 30 s notice goes out while the first leaf still waits, the
/// rollback at 50 s keeps the grant's start, and the delivered original leaves no notice state.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_first_attempt_is_told_at_thirty_seconds_from_its_grant() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 7_272_796;
    let _on = owner_input::force_pre_key_hold_for_test(channel);
    let start = super::NOTICE_START;
    let registry = ChannelMailboxRegistry::default();
    let mailbox = owner(&registry, channel, 1).await;
    super::super::test_clock::pin(channel, start);
    let (notice, calls) = super::recorded(|_| super::answered(Ok(Some(904))));
    let looks = Arc::new(AtomicUsize::new(0));
    let first = looks.clone();
    let before = move |_: &Front| {
        // The 30 s tick's wake looks again right after the rollback; that look waits past the read.
        let cold = first.fetch_add(1, Ordering::SeqCst) == 0;
        Box::pin(async move {
            tokio::time::sleep(Duration::from_secs(if cold { 50 } else { 2 })).await;
        }) as Pin<Box<dyn Future<Output = ()> + Send>>
    };
    let answers = AtomicUsize::new(0);
    let answer = move |_: &str| match answers.fetch_add(1, Ordering::SeqCst) {
        0 => {
            owner_input::vetoed("cold_window");
            Completion::ReadinessHeld("cold_window".into())
        }
        _ => Completion::Submitted,
    };
    let drive = Arc::new(Drive {
        mailbox: mailbox.clone(),
        channel,
        handoff: handoff(mailbox.clone(), channel, before, answer),
        settled: None,
        notice: Some(notice),
    });
    wake(drive.clone());
    super::at(channel, start, 29_900).await;
    assert!(calls.lock().unwrap().is_empty());
    super::at(channel, start, 30_100).await;
    assert_eq!(
        super::posts(&calls),
        [format!("{start}:1")],
        "told during the first leaf"
    );
    super::at(channel, start, 51_000).await;
    let held = snapshot(&mailbox).await;
    assert_eq!(held["readiness_holds"][0]["started_at_ms"], start, "{held}");
    assert_eq!(held["items"].as_array().map(Vec::len), Some(1), "{held}");
    wake(drive);
    let delivered = settled(&mailbox).await;
    assert!(delivered["readiness_holds"].is_null(), "{delivered}");
    assert!(delivered["hold_notices"].is_null(), "{delivered}");
    assert_eq!(looks.load(Ordering::SeqCst), 2);
}
