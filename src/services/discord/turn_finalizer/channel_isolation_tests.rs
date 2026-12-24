use super::*;
use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
use serenity::model::id::{MessageId, UserId};
use std::sync::atomic::Ordering;

struct BridgeTurn {
    key: TurnKey,
    token: Arc<CancelToken>,
}

async fn start(shared: &Arc<SharedData>, channel: u64, message: u64) -> BridgeTurn {
    let key = TurnKey::new(
        ChannelId::new(channel),
        message,
        shared.restart.current_generation,
    );
    let token = Arc::new(CancelToken::new());
    assert!(
        crate::services::discord::mailbox_try_start_turn(
            shared,
            key.channel_id,
            token.clone(),
            UserId::new(7),
            MessageId::new(key.user_msg_id),
        )
        .await
    );
    shared.restart.global_active.fetch_add(1, Ordering::Relaxed);
    shared
        .turn_finalizer
        .register_start_with_completion_admission(
            key,
            ProviderKind::Codex,
            RelayOwnerKind::None,
            CompletionAdmissionPlan::Immediate,
            shared,
        );
    BridgeTurn { key, token }
}

async fn finish(shared: &Arc<SharedData>, key: TurnKey) -> FinalizeOutcome {
    shared
        .turn_finalizer
        .submit_terminal_with_claim_snapshot(
            key,
            ProviderKind::Codex,
            TerminalEvent::Complete,
            FinalizeContext::bridge(),
            None,
            shared.clone(),
        )
        .await
}

fn released(outcome: &FinalizeOutcome, turn: &BridgeTurn) -> bool {
    matches!(
        outcome,
        FinalizeOutcome::Finalized { removed_token: Some(token), .. }
            if Arc::ptr_eq(token, &turn.token)
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bridge_settlement_waiting_on_one_channel_holds_no_other_channel() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let a = start(&shared, 9_054_100, 9_054_101).await;
    let b = start(&shared, 9_054_200, 9_054_201).await;

    let (release, gate) = std::sync::mpsc::channel::<()>();
    let (entered, holding) = oneshot::channel();
    let mailbox = shared.mailbox(a.key.channel_id);
    let held = tokio::spawn(async move {
        mailbox
            .v2_request(move |_| {
                let _ = entered.send(());
                let _ = gate.recv();
                Ok(())
            })
            .await
    });
    await_within(holding, WAIT_CAP).await.unwrap();

    let mut first = Box::pin(finish(&shared, a.key));
    assert!(futures::poll!(first.as_mut()).is_pending());
    let second = tokio::time::timeout(Duration::from_secs(10), finish(&shared, b.key)).await;
    let waiting = futures::poll!(first.as_mut()).is_pending();
    drop(release);
    held.await.unwrap().unwrap();
    let first = if waiting {
        await_within(first, WAIT_CAP).await
    } else {
        panic!("A settled while its mailbox was held");
    };

    assert!(
        second.is_ok_and(|outcome| released(&outcome, &b)),
        "B's bridge settlement waited for A's mailbox"
    );
    assert!(released(&first, &a));
    assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
    for turn in [&a, &b] {
        assert!(matches!(
            finish(&shared, turn.key).await,
            FinalizeOutcome::AlreadyFinalized
        ));
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_channel_settles_again_after_its_idle_actor_retired() {
    test_support::with_isolated_runtime_root(|| async {
        let shared = crate::services::discord::make_shared_data_for_tests();
        for message in [9_054_301, 9_054_302] {
            let turn = start(&shared, 9_054_300, message).await;
            assert!(released(&finish(&shared, turn.key).await, &turn));
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
            tokio::time::sleep(COMPLETION_ADMISSION_TTL + RECONCILE_INTERVAL * 3).await;
            assert!(!shared.turn_finalizer.lanes.is_open(turn.key.channel_id));
        }
    })
    .await;
}
