use super::*;
#[cfg(unix)]
use crate::services::discord::runtime_bootstrap::test_fixture::queued_intervention as item;

#[cfg(unix)]
use crate::services::turn_orchestrator::QueuePersistenceContext;

#[cfg(unix)]
#[tokio::test]
async fn c2_sigterm_handler_dispatch_persists_and_consumes_shutdown_slot() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let temp = tempfile::tempdir().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        temp.path(),
    );
    let shared = crate::services::discord::make_shared_data_for_tests();
    let provider = ProviderKind::Codex;
    let channel = ChannelId::new(6_325_607);
    shared.last_message_ids.insert(channel, 99);
    shared
        .restart
        .shutdown_remaining
        .store(2, std::sync::atomic::Ordering::SeqCst);
    let (send, receive) = tokio::sync::oneshot::channel();
    let shared_at_final = shared.clone();
    SIGTERM_FOR_TEST.with(|slot| {
        *slot.borrow_mut() = Some(SigtermForTest {
            signal: receive,
            before_final: Box::new(move || {
                let restart = &shared_at_final.restart;
                assert!(
                    !restart
                        .shutdown_counted
                        .load(std::sync::atomic::Ordering::SeqCst)
                );
                assert_eq!(
                    restart
                        .shutdown_remaining
                        .load(std::sync::atomic::Ordering::SeqCst),
                    2,
                    "slot consumed before the final save"
                );
                shared_at_final.last_message_ids.insert(channel, 100);
            }),
        })
    });
    let handler = run_bot_spawn_sigterm_handler(&shared, provider.clone());
    send.send(()).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), handler)
        .await
        .expect("handler completes")
        .expect("handler join");
    let checkpoint = runtime_store::last_message_root()
        .unwrap()
        .join("codex")
        .join(format!("{}.txt", channel.get()));
    assert_eq!(
        std::fs::read_to_string(&checkpoint)
            .ok()
            .map(|value| value.trim().to_owned()),
        Some("100".into()),
        "the final save did not run"
    );
    assert!(
        shared
            .restart
            .shutdown_counted
            .load(std::sync::atomic::Ordering::SeqCst)
    );
    assert_eq!(
        shared
            .restart
            .shutdown_remaining
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[cfg(unix)]
#[tokio::test]
async fn c2_sigterm_preserves_owner_queue_and_checkpoints_through_both_drains() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let temp = tempfile::tempdir().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        temp.path(),
    );
    let shared = crate::services::discord::make_shared_data_for_tests();
    let provider = ProviderKind::Codex;
    let channel = ChannelId::new(6_325_591);
    let persistence = QueuePersistenceContext::new(&provider, &shared.token_hash, None);
    let mailbox = shared.mailboxes.handle(channel);
    for id in [channel.get() + 10, channel.get() + 11] {
        crate::services::turn_orchestrator::test_support::admit_v2_fixture(
            &mailbox,
            channel,
            item(id, "shutdown input"),
            &persistence,
        )
        .await
        .unwrap();
    }
    shared.last_message_ids.insert(channel, channel.get() + 30);
    let (path, _) = crate::services::turn_orchestrator::v2_queue(&persistence, channel).unwrap();
    let checkpoint = runtime_store::last_message_root()
        .unwrap()
        .join("codex")
        .join(format!("{}.txt", channel.get()));
    let before = std::fs::read(&path).unwrap();
    let original_ids = [channel.get() + 10, channel.get() + 11];
    let snapshot = crate::services::turn_orchestrator::read_channel_queue(
        &provider,
        &shared.token_hash,
        channel,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        snapshot
            .items
            .iter()
            .map(|item| item.message_id)
            .collect::<Vec<_>>(),
        original_ids
    );
    let corrupt = b"{invalid v2 bytes";
    let drains = persist_sigterm_state(&shared, &provider, || {
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(
            std::fs::read_to_string(&checkpoint).unwrap().trim(),
            (channel.get() + 30).to_string()
        );
        std::fs::write(&path, corrupt).unwrap();
        shared.last_message_ids.insert(channel, channel.get() + 31);
        assert!(
            crate::services::turn_orchestrator::read_channel_queue(
                &provider,
                &shared.token_hash,
                channel,
            )
            .is_err()
        );
    })
    .await;

    for drain in drains {
        assert!(
            drain.persistence_errors.is_empty(),
            "{:?}",
            drain.persistence_errors
        );
        assert_eq!(drain.queued_count, 2);
    }
    assert_eq!(std::fs::read(&path).unwrap(), corrupt);
    assert!(
        crate::services::turn_orchestrator::read_channel_queue(
            &provider,
            &shared.token_hash,
            channel,
        )
        .is_err()
    );
    let held = mailbox
        .v2_request(|slot| {
            Ok(slot
                .as_ref()
                .unwrap()
                .snapshot
                .items
                .iter()
                .map(|item| item.message_id)
                .collect::<Vec<_>>())
        })
        .await
        .unwrap();
    assert_eq!(held, original_ids);
    assert_eq!(
        std::fs::read_to_string(checkpoint).unwrap().trim(),
        (channel.get() + 31).to_string()
    );
}
