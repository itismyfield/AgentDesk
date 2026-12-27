use super::*;
use crate::db::dispatched_sessions::termination::clear_delivery_marker_pg;

type LockedMarker<'a> = (sqlx::Transaction<'static, sqlx::Postgres>, &'a str, String);

async fn lock_delivery_marker<'a>(
    shared: &SharedData,
    channel_id: ChannelId,
    session_key: Option<&'a str>,
) -> Option<LockedMarker<'a>> {
    let pool = shared.pg_pool.as_ref()?;
    let session_key = session_key
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    let thread_channel_id = channel_id.get().to_string();
    let locked = async {
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(1752, hashtext($1))")
            .bind(&thread_channel_id)
            .execute(&mut *tx)
            .await?;
        Ok::<_, sqlx::Error>(tx)
    };
    match locked.await {
        Ok(tx) => Some((tx, session_key, thread_channel_id)),
        Err(error) => {
            tracing::warn!(
                "[outbox] failed to lock terminal delivery marker at turn start for channel {}: {}",
                channel_id,
                error
            );
            None
        }
    }
}

async fn release_delivery_marker(
    (mut tx, session_key, thread_channel_id): LockedMarker<'_>,
    clear: bool,
) {
    if clear
        && let Err(error) = clear_delivery_marker_pg(&mut tx, session_key, &thread_channel_id).await
    {
        tracing::warn!(
            "[outbox] failed to clear terminal delivery marker after turn start for channel {}: {}",
            thread_channel_id,
            error
        );
    }
    if let Err(error) = tx.commit().await {
        tracing::warn!(
            "[outbox] failed to commit terminal delivery marker cleanup after turn start for channel {}: {}",
            thread_channel_id,
            error
        );
    }
}

pub(in crate::services::discord) async fn mailbox_try_start_turn_with_terminal_marker_cleanup(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    cancel_token: Arc<CancelToken>,
    request_owner: UserId,
    user_msg_id: MessageId,
    (session_key, front): (
        Option<&str>,
        Option<crate::services::turn_orchestrator::OwnerFront>,
    ),
) -> bool {
    let marker = lock_delivery_marker(shared, channel_id, session_key).await;
    let started = crate::services::discord::queue_io::mailbox_try_start_turn_behind_queue(
        shared,
        channel_id,
        cancel_token,
        request_owner,
        user_msg_id,
        front,
    )
    .await;
    if let Some(marker) = marker {
        release_delivery_marker(marker, started).await;
    }
    started
}

pub(super) async fn cleanup_terminal_delivery_marker_after_turn_start(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    session_key: Option<&str>,
) {
    if let Some(marker) = lock_delivery_marker(shared, channel_id, session_key).await {
        release_delivery_marker(marker, true).await;
    }
}

pub(super) async fn token_released(
    shared: &SharedData,
    channel: ChannelId,
    mailbox: &crate::services::turn_orchestrator::ChannelMailboxHandle,
    expected: &Arc<CancelToken>,
) -> Result<(), String> {
    let finished = shared.mailboxes.turn_finished(channel);
    let wait = finished.wait();
    tokio::pin!(wait);
    let ready = futures::poll!(&mut wait).is_ready();
    let active = mailbox.cancel_token().await.map_err(|e| format!("{e:?}"))?;
    if active
        .as_ref()
        .is_some_and(|active| Arc::ptr_eq(active, expected))
    {
        if !ready {
            wait.await;
        }
        let active = mailbox.cancel_token().await.map_err(|e| format!("{e:?}"))?;
        if active
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, expected))
        {
            return Err("turn-finished signal did not release the failed token".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::turn_orchestrator::Intervention;
    use std::time::Instant;

    struct ScopedRuntimeRoot {
        _lock: std::sync::MutexGuard<'static, ()>,
        _temp: tempfile::TempDir,
        previous: Option<std::ffi::OsString>,
    }

    impl Drop for ScopedRuntimeRoot {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", value) },
                None => unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") },
            }
        }
    }

    fn scoped_runtime_root() -> ScopedRuntimeRoot {
        let lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let previous = std::env::var_os("AGENTDESK_ROOT_DIR");
        let temp = tempfile::tempdir().expect("temp runtime root");
        unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
        ScopedRuntimeRoot {
            _lock: lock,
            _temp: temp,
            previous,
        }
    }

    fn queued_user_intervention(message_id: MessageId) -> Intervention {
        use crate::services::turn_orchestrator::test_support::queue_input;
        queue_input(
            message_id.get(),
            5_937,
            crate::services::discord::runtime_store::process_generation(),
            "queued inbound",
            Instant::now,
        )
    }

    #[tokio::test(flavor = "current_thread")]
    async fn text_intake_turn_start_waits_behind_queued_inbound() {
        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(5_937_301);
        let queued = MessageId::new(5_937_302);
        let arrival = MessageId::new(5_937_303);
        let persistence = crate::services::discord::queue_dispatch::persistence_context(
            &shared, &provider, channel_id,
        );
        let mailbox = shared.mailbox(channel_id);
        crate::services::turn_orchestrator::test_support::admit_v2_fixture(
            &mailbox,
            channel_id,
            queued_user_intervention(queued),
            &persistence,
        )
        .await
        .unwrap();

        let started = mailbox_try_start_turn_with_terminal_marker_cleanup(
            &shared,
            channel_id,
            Arc::new(CancelToken::new()),
            UserId::new(5_937),
            arrival,
            (None, None),
        )
        .await;

        assert!(
            !started,
            "text intake must not take the idle slot ahead of a queued inbound message"
        );
        let originals = mailbox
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
        assert_eq!(originals, [queued.get()]);
        assert!(mailbox.snapshot().await.cancel_token.is_none());
        assert!(
            shared.pg_pool.is_none(),
            "this test drives the no-pool branch of the production entry point"
        );
    }
}
