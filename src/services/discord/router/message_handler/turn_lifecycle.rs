use super::*;

pub async fn token_released(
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

        let started = crate::services::discord::queue_io::mailbox_try_start_turn_behind_queue(
            &shared,
            channel_id,
            Arc::new(CancelToken::new()),
            UserId::new(5_937),
            arrival,
            None,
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
