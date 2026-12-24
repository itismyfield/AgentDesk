use super::*;
use crate::test_support::wait::poll_within;

#[tokio::test(start_paused = true)]
async fn first_http_row_mismatch_releases_only_its_claim_for_periodic_recheck() {
    use crate::services::discord::queue_io::input_owner::drive;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 9_884_021;
    let message = 9_884_022;
    let registry = ChannelMailboxRegistry::default();
    let queue = registry.handle(ChannelId::new(channel));
    let path = crate::services::discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("claude/idle-first-http")
        .join(format!("{channel}.json"));
    queue
        .v2_adopt(path, "idle-first-http".into())
        .await
        .unwrap();
    let original: PendingQueueItem = serde_json::from_value(json!({
        "channel_id":channel,"message_id":message,"author_id":7,"author_is_bot":true,
        "queued_generation":1,"source_message_ids":[message],"text":"first HTTP input"
    }))
    .unwrap();
    queue
        .v2_admit_ticket_with_context(
            original.clone(),
            "first-http".into(),
            json!({"origin":"headless","source":"ha"}),
        )
        .await
        .unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let (sent, mut delivered) = tokio::sync::mpsc::unbounded_channel();
    let drive = Arc::new(Drive {
        shutdown: None,
        mailbox: queue.clone(),
        channel,
        settled: None,
        notice: None,
        handoff: Arc::new({
            let (queue, reads) = (queue.clone(), reads.clone());
            move |front| {
                let (queue, reads, sent) = (queue.clone(), reads.clone(), sent.clone());
                Box::pin(async move {
                    let claim = claim_turn(&queue, message, &front).await?.unwrap();
                    let (settled, answer) = tokio::sync::oneshot::channel();
                    let owner = OwnerTurn {
                        mailbox: queue,
                        claim,
                        settled,
                        runtime: None,
                        origin: InputOrigin::HttpStart,
                        late: Default::default(),
                        recovery: Default::default(),
                        refusal: Default::default(),
                    };
                    let expiry = ["expired_herdr_row_changed", "expired_herdr_start_pending"];
                    if let Some(reason) = expiry.get(reads.fetch_add(1, Ordering::SeqCst)) {
                        owner.defer_expiry(reason).await;
                    } else {
                        owner.complete_locally().await;
                        sent.send(front.1).unwrap();
                    }
                    answer.await.unwrap()
                })
            }
        }),
    });
    drive::wake(drive.clone());
    let arrived = tokio::time::timeout(Duration::from_secs(10), delivered.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(arrived.message_id, message);
    assert_eq!(arrived.text, original.text);
    assert_eq!(reads.load(Ordering::SeqCst), 3);
    assert!(delivered.try_recv().is_err());
    queue
        .v2_request(|slot| {
            let owner = slot.as_ref().unwrap();
            assert!(owner.front().is_none() && !owner.front_outstanding());
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn busy_front_reobserves_only_proven_transients_within_one_call() {
    use crate::services::discord::queue_io::input_owner::admission::Admission;
    use crate::services::discord::queue_io::input_owner::drive::claim_turn;
    use crate::services::discord::shared_state::test_rest::recording_mock;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = crate::services::discord::make_shared_data_for_tests();
    use crate::services::discord::queue_io::input_owner::refusal::{Cause, Failure, NoKey};
    for (offset, (refusal, retry, stop)) in [
        (
            Failure::veto(NoKey::new(Cause::WriterBusy, "LockContended")),
            true,
            false,
        ),
        (
            Failure::veto(NoKey::new(
                Cause::SourceAuthorityBusy,
                "busy_target_identity_unavailable: source_authority_busy",
            )),
            true,
            false,
        ),
        (
            Failure::veto(NoKey::new(Cause::TurnChanged, "TurnChanged")),
            true,
            false,
        ),
        (
            Failure::from("WriteUncertain(\"TurnChanged\")"),
            false,
            false,
        ),
        (
            Failure::veto(NoKey::new(Cause::WriterBusy, "LockContended")),
            false,
            true,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let channel = 100_000_009_284_210 + offset as u64;
        let id = ChannelId::new(channel);
        let message = channel + 10;
        let mailbox = shared.mailbox(id);
        let path = crate::services::discord::runtime_store::discord_pending_queue_root()
            .unwrap()
            .join(format!("fast-{channel}.json"));
        mailbox
            .v2_adopt(path, shared.token_hash.clone())
            .await
            .unwrap();
        let original: PendingQueueItem = serde_json::from_value(serde_json::json!({
            "channel_id": channel, "message_id": message, "author_id": 7, "queued_generation": 1,
            "source_message_ids": [message], "text": "busy original", "queue_notice_claimed": false
        }))
        .unwrap();
        assert!(matches!(
            admit(&mailbox, &original, AdmissionTicket::new()).await,
            Admission::Accepted(_)
        ));
        let front = mailbox
            .v2_request(|slot| {
                let owner = slot.as_mut().unwrap();
                let front = owner.front().unwrap();
                assert!(owner.grant_front(&front)?);
                Ok(front)
            })
            .await
            .unwrap();
        let (log, _rest) = recording_mock(message + 10, channel).await;
        let started = tokio::time::Instant::now();
        let mut attempts = 0;
        let (result, regrant) = owned_busy::retry_front(
            &mailbox,
            front.clone(),
            Some(GrantFence::for_runtime(&shared.restart)),
            |front| {
                attempts += 1;
                let first = attempts == 1;
                let refusal = refusal.clone();
                let queue = mailbox.clone();
                let shared = shared.clone();
                async move {
                    assert_eq!(front.1.message_id, message);
                    if first {
                        queue
                            .v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front))
                            .await?;
                        if stop {
                            shared.restart.legacy_sigterm();
                        }
                        return Err(refusal);
                    }
                    let claim = claim_turn(&queue, message, &front).await?.unwrap();
                    queue
                        .v2_request(move |slot| {
                            let owner = slot.as_mut().unwrap();
                            Ok(owner.complete_claimed_locally(
                                (claim.front(), claim.number()),
                                claim.followers().len(),
                            ))
                        })
                        .await?
                        .map_err(Failure::from)
                }
            },
        )
        .await;
        assert_eq!(result.is_ok(), retry);
        assert_eq!(regrant.is_some(), retry);
        assert_eq!(attempts, 1 + usize::from(retry));
        assert!(started.elapsed() < Duration::from_secs(1));
        if retry {
            super::super::held_effects::settle(
                (&shared, &ProviderKind::Claude),
                &mailbox,
                channel,
                &front,
                &result,
            )
            .await;
        }
        assert!(
            log.lock()
                .unwrap()
                .iter()
                .all(|(method, _)| method != "POST")
        );
        let remaining = mailbox
            .v2_request(|slot| Ok(slot.as_ref().unwrap().front()))
            .await
            .unwrap();
        assert_eq!(
            remaining.as_ref().map(|(_, item)| item.message_id),
            (!retry).then_some(message)
        );
    }
}

/// A boot re-adopts a channel's kept V2 queue and wakes its owner drive, which grants the kept front
/// and hands it to the idle start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_boot_recovery_hands_the_kept_front_to_the_owner_drive() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = poise::serenity_prelude::ChannelId::new(7_272_596);
    let persistence = crate::services::discord::queue_dispatch::persistence_context;
    let persisted = persistence(&shared, &shared.provider, channel);
    let queue = crate::services::turn_orchestrator::v2_queue(&persisted, channel).unwrap();
    let kept: PendingQueueItem = serde_json::from_value(json!({"author_id":7,
        "message_id":72_725_961,"channel_id":channel.get(),"source_message_ids":[72_725_961],
        "queued_generation":1,"text":"kept"}))
    .unwrap();
    {
        let before = ChannelMailboxRegistry::default();
        let handle = before.handle(channel);
        handle.v2_adopt(queue.0, queue.1).await.unwrap();
        let _ = admit(&handle, &kept, AdmissionTicket::new()).await;
    }
    let wakes = crate::services::discord::queue_io::cancel_backstop_test_support::owner_wakes;
    let before = wakes(channel);
    recover(&shared, channel).await;
    assert!(wakes(channel) > before, "recovery did not wake the drive");
    let mailbox = shared.mailbox(channel);
    let granted = || {
        mailbox.v2_request(|s| {
            Ok(s.as_ref()
                .is_some_and(|o| o.last_grant_number_for_test() != 0))
        })
    };
    let sample = async || {
        let handed = granted().await.unwrap();
        handed.then_some(()).ok_or_else(|| "front pending".into())
    };
    poll_within(sample, Duration::from_secs(5), "kept front grant")
        .await
        .unwrap();
}

/// Carries the real turn claim into the normal launch hook and its input settlement.
pub(crate) fn claimed_root_recovery_launch(
    owner: OwnerTurn,
    text: &str,
    expected_origin: InputOrigin,
) -> scope::LaunchHook {
    let OwnerTurn {
        mailbox,
        runtime,
        claim,
        settled,
        origin,
        ..
    } = owner;
    assert_eq!(
        origin, expected_origin,
        "the real idle claim keeps its input origin"
    );
    let original = &claim.front().1;
    let sources = match original.source_message_ids.as_slice() {
        [] => vec![original.message_id.to_string()],
        ids => ids.iter().map(u64::to_string).collect(),
    };
    let shared = runtime.expect("the real idle claim carries its runtime");
    let native = native_input::tests::owned_for_test(&shared, &claim);
    let registration = Registration {
        native: Some(native),
        mailbox,
        execution: Execution::LocalTui,
        origin,
        phase: target::Phase::Absent,
        attempt: json!({"nonce":busy_inject::fresh_nonce(),"provider":"claude",
            "target":null,"source":{"kind":"pre_source","expected_session_id":null,
                "expected_transcript":null,"binding_watermark":null}}),
        sources,
        transcript: std::path::PathBuf::new(),
        herdr: None,
        author: original.author_id.to_string(),
        name: "recovery fixture".into(),
        clock: Arc::new(|| chrono::Utc::now().timestamp_millis().max(0) as u64),
        until_done: None,
        native_pin_submitted: None,
        observation: None,
        recovery: Default::default(),
    };
    created(
        registration,
        text.into(),
        (scope::Lineage::Created, None),
        (Some(claim), reply_once(Some(settled)), Default::default()),
    )
}
