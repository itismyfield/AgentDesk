use super::kickoff::pause_before_take;
use super::*;

fn item(id: u64) -> Intervention {
    Intervention {
        author_id: UserId::new(7),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: 1,
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: format!("queue {id}"),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

/// A head that reaches its retry cap between selection and take goes back to the front, in
/// memory and on disk, and the automatic dequeue moves on to the eligible tail.
#[tokio::test(flavor = "current_thread")]
async fn automatic_dequeue_restores_a_head_capped_after_selection_and_takes_the_tail() {
    use super::super::busy_followup_retry_store::{MAX_BUSY_RETRY_COUNT, record_busy_retry};
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let shared = make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(6_325_431);
    let (head, tail) = (item(6_325_432), item(6_325_433));
    shared
        .mailbox(channel)
        .replace_queue(
            vec![head.clone(), tail.clone()],
            persistence_context(&shared, &provider, channel),
        )
        .await;
    for _ in 1..MAX_BUSY_RETRY_COUNT {
        record_busy_retry(&provider, channel.get(), 6_325_432, 6_325_434).unwrap();
    }
    let (entered, release) = pause_before_take(channel);
    let select = mailbox_take_next_automatic_intervention(&shared, &provider, channel);
    let cap = async {
        entered.await.unwrap();
        let decision = record_busy_retry(&provider, channel.get(), 6_325_432, 6_325_434).unwrap();
        assert!(
            decision.capped,
            "the selected head reaches its cap before the take"
        );
        release.send(()).unwrap();
    };
    let (selected, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(select, cap)
    })
    .await
    .unwrap();
    assert_eq!(
        selected.intervention.as_ref().map(|item| item.message_id),
        Some(tail.message_id)
    );
    assert!(selected.persistence_error.is_none());
    let snapshot = shared.mailbox(channel).snapshot().await;
    let queued: Vec<_> = snapshot
        .intervention_queue
        .iter()
        .map(|item| item.message_id)
        .collect();
    assert_eq!(queued, [head.message_id]);
    assert_eq!(snapshot.pending_user_dispatch, Some(tail.message_id));
    let (disk, _) = crate::services::turn_orchestrator::load_channel_pending_queue_for_tests(
        &provider,
        &shared.token_hash,
        channel,
    );
    let on_disk: Vec<_> = disk.iter().map(|item| item.message_id).collect();
    assert_eq!(on_disk, [head.message_id]);
    shared.mailboxes.remove_fixture_for_test(channel);
}

mod retry_sweep {
    use std::fs;

    use serenity::model::id::ChannelId;

    use crate::services::discord::busy_followup_retry_store::sweep_test_support::{
        legacy, load_in_root, save_in_root, sweep_expired_in_root_at, with_root,
    };
    use crate::services::discord::busy_followup_retry_store::{
        BusyFollowupRetryState, release_notice,
    };
    use crate::services::discord::{InflightTurnState, runtime_store};
    use crate::services::provider::ProviderKind;

    /// Checks that age removes only the unspent binding after a terminal answer.
    #[test]
    fn sweeps_delete_only_unspent_bindings_however_old() {
        with_root(|| {
            let provider = ProviderKind::Claude;
            let root = runtime_store::discord_busy_followup_retries_root().expect("store root");
            let now = 1_000 + 25 * 60 * 60 * 1_000;
            let channel = root.join("claude/48884");
            let seed = |id: u64, state: &BusyFollowupRetryState| {
                save_in_root(&root, &provider, 48_884, id, state).expect("seed");
            };
            seed(48_885, &legacy(900, 1, 1_000));
            seed(48_886, &legacy(901, 0, 1_000));
            let capped = BusyFollowupRetryState::charge(None, 902, 300_000, 1_000);
            seed(48_887, &capped);
            fs::write(channel.join("48888.json"), b"{").expect("unreadable record");
            let mut answered = InflightTurnState::new(
                provider.clone(),
                48_884,
                None,
                7,
                48_887,
                902,
                "answered".into(),
                None,
                None,
                None,
                None,
                0,
            );
            answered.busy_followup_retry_user_msg_id = 48_887;
            release_notice(&provider, ChannelId::new(48_884), &answered);
            let capped = BusyFollowupRetryState {
                notice_bound: false,
                ..capped
            };
            assert_eq!(sweep_expired_in_root_at(&root, now), 1);
            assert!(load_in_root(&root, &provider, 48_884, 48_885).is_some());
            assert!(load_in_root(&root, &provider, 48_884, 48_886).is_none());
            assert_eq!(load_in_root(&root, &provider, 48_884, 48_887), Some(capped));
            assert!(channel.join("48888.json").exists());
        });
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn hosted_promote_permission_release_wakes_unchanged_activity_once() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    static BLOCKED: AtomicBool = AtomicBool::new(true);
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let mut shared = make_shared_data_for_tests();
    Arc::get_mut(&mut shared)
        .unwrap()
        .router_ports
        .promote_readiness_blocked = |_, _, _| {
        Box::pin(async {
            tokio::task::yield_now().await;
            BLOCKED.load(Ordering::Acquire)
        })
    };
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(6_325_450);
    let msg = MessageId::new(6_325_451);
    shared
        .mailbox(channel)
        .replace_queue(
            vec![item(msg.get())],
            persistence_context(&shared, &provider, channel),
        )
        .await;

    let wakes = Arc::new(AtomicUsize::new(0));
    let count = wakes.clone();
    let _hook = super::super::queue_io::set_idle_queue_kick_hook_for_tests(Arc::new(
        move |shared, provider, candidate, reason| {
            let count = count.clone();
            Box::pin(async move {
                if candidate != channel {
                    return None;
                }
                assert_eq!(reason, "hosted_promote_ready");
                let mailbox = shared.mailbox(channel);
                assert_eq!(
                    mailbox.snapshot().await.intervention_queue[0].message_id,
                    msg
                );
                mailbox
                    .replace_queue(Vec::new(), persistence_context(&shared, &provider, channel))
                    .await;
                count.fetch_add(1, Ordering::SeqCst);
                Some(IdleQueueKickoffChannelOutcome { started: true })
            })
        },
    ));
    let transition = shared
        .session_transition_locks
        .lock(channel)
        .lock_owned()
        .await;
    assert!(
        mailbox_take_next_automatic_under_transition(&shared, &provider, channel, transition)
            .await
            .intervention
            .is_none()
    );
    observe_hosted_promote_releases(&shared).await;
    assert_eq!(wakes.load(Ordering::Acquire), 0);
    assert_eq!(
        shared.mailbox(channel).snapshot().await.intervention_queue[0].message_id,
        msg
    );

    BLOCKED.store(false, Ordering::Release);
    tokio::join!(
        observe_hosted_promote_releases(&shared),
        observe_hosted_promote_releases(&shared)
    );
    crate::test_support::wait::poll_within(
        async || {
            (wakes.load(Ordering::Acquire) == 1)
                .then_some(())
                .ok_or_else(|| "hosted gate wake not observed".to_owned())
        },
        crate::test_support::wait::WAIT_CAP,
        "explicit hosted gate opens without an activity change",
    )
    .await
    .unwrap();
    assert!(
        shared
            .mailbox(channel)
            .snapshot()
            .await
            .intervention_queue
            .is_empty()
    );
    assert!(shared.restart.hosted_promote_holds.is_empty());
}
