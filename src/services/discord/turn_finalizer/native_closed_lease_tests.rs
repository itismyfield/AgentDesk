use super::*;

#[tokio::test]
async fn closed_episode_live_retry_acks_once_after_receipt_row_clear_refusal_pg() {
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::turn_finalizer::{
        actor_state::Phase, terminal_handler::native_policy,
    };
    use crate::services::discord::{inflight, turn_completion_events};
    use crate::services::turn_orchestrator::{QueuePersistenceContext, ReleaseCommit};
    use adk_test_support::test_support::wait::{WAIT_CAP, poll_within};
    use serde_json::json;
    use std::sync::atomic::Ordering;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = b2b_shared(Some(pool.clone()));
    let namespace = format!("claude/{}", shared.token_hash);
    let channel = 9_284_050;
    let f = Fixture::at_namespace(
        runtime.path().join("runtime/injected_frames.json"),
        channel,
        channel + 1,
        true,
        json!({"host":"herdr","owner":"fixture-pane","execution_nonce":"incarnation-1"}),
        &namespace,
    );
    let (key, actor) = b2b_active(&f, &shared).await;
    let mut row = b2b_row(&f);
    row.session_key = Some("closed-episode-session".into());
    inflight::save_inflight_state(&row).unwrap();
    let row = inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel).unwrap();
    let mut entry = LedgerEntry::registered(
        key,
        ProviderKind::Claude,
        RelayOwnerKind::None,
        None,
        CompletionAdmissionPlan::AfterTerminalProjectionAndDispositionSettled,
        None,
    );
    entry.completion_admission.native_input = Some(false);
    let prepared = NativePrepared::capture(
        &f.history,
        &namespace,
        f.ticket.clone(),
        key,
        Some(actor.clone()),
        &shared,
    )
    .await
    .unwrap();
    f.history
        .note_native_any_key(&namespace, &f.ticket)
        .unwrap();
    prepared.install_control(&f.history, &shared).await.unwrap();
    let input = serde_json::to_string(&(&namespace, &f.ticket.key)).unwrap();
    entry
        .native_inputs
        .insert(input.clone(), Arc::new(prepared));
    let source = f.ticket.source.as_ref().unwrap();
    let submitted = chrono::DateTime::parse_from_rfc3339("2026-12-15T17:41:55+09:00")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let mut transcript = String::new();
    for id in ["F1", "F2", "F3"] {
        let prompt = json!({"type":"user","uuid":id,"sessionId":"native","timestamp":submitted,"message":{"content":id}});
        transcript.push_str(&format!("{prompt}\n"));
    }
    let terminal = json!({"type":"assistant","uuid":"answer","sessionId":"native","apiBlockIndex":0,
        "message":{"role":"assistant","id":"answer","stop_reason":"end_turn",
            "content":[{"type":"text","text":"done"}]}});
    let closer =
        json!({"type":"system","subtype":"turn_duration","sessionId":"native","durationMs":23});
    std::fs::write(
        &source.transcript,
        format!("{transcript}{terminal}\n{closer}\n"),
    )
    .unwrap();
    assert_eq!(
        crate::services::tui_o::writer::input_facts::native::closed_episode(
            &source.transcript,
            &source.session_id,
            (source.file[0], source.file[1]),
            source.offset,
            std::fs::metadata(&source.transcript).unwrap().len(),
            submitted
        ),
        Some(source.offset)
    );
    let proof = json!({"row": row, "file": source.file, "start": source.offset,
        "end": std::fs::metadata(&source.transcript).unwrap().len()});
    let stale_boot = crate::services::discord::turn_finalizer::native_prepare::BootInputs::prepare(
        &runtime.path().join("runtime"),
        2,
    )
    .unwrap();
    let revision = f
        .history
        .native_classification_revision_for_channel(channel)
        .unwrap();
    shared.restart.global_active.store(2, Ordering::SeqCst);
    let mailbox = shared.mailbox(key.channel_id);
    mailbox
        .v2_adopt(
            runtime.path().join("runtime/closed-queue.json"),
            namespace.clone(),
        )
        .await
        .unwrap();
    for (queued_message, text) in [(channel + 2, "B"), (channel + 3, "C"), (channel + 4, "D")] {
        let original=serde_json::from_value(json!({"author_id":7,"message_id":queued_message,
            "channel_id":channel,"source_message_ids":[queued_message],"queued_generation":1,"text":text})).unwrap();
        mailbox
            .v2_admit_ticket(original, format!("admission-{queued_message}"))
            .await
            .unwrap();
    }
    let front = mailbox
        .v2_request(|slot| slot.as_ref().ok_or("owner missing")?.episode_front())
        .await
        .unwrap();
    assert_eq!(front.as_ref().unwrap().1, channel + 2);
    let message = serenity::model::id::MessageId::new(key.user_msg_id);
    let nonce = &f.ticket.owning_episode.as_ref().unwrap().turn_nonce;
    let persistence = QueuePersistenceContext::new(&ProviderKind::Claude, &shared.token_hash, None);
    let wrong = mailbox
        .release_turn_lease_if_matches(
            actor.clone(),
            message,
            nonce.clone(),
            std::time::Instant::now(),
            persistence.clone(),
            Some(ReleaseCommit::VerifiedClosedEpisode {
                input: "different custody".into(),
                front: front.clone(),
                apply: Box::new(|| panic!("a mismatched custody must not write its proof")),
                released: Box::new(|| panic!("a mismatched custody must not release the actor")),
            }),
        )
        .await;
    assert!(wrong.removed_token.is_none());
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 2);
    let before = f.history.native_settlement(&namespace, &f.ticket).unwrap();
    assert!(before.outcome.is_none() && before.closed_episode_proof().is_none());
    let released = mailbox
        .release_turn_lease_if_matches(
            actor.clone(),
            message,
            nonce.clone(),
            std::time::Instant::now(),
            persistence,
            Some(ReleaseCommit::VerifiedClosedEpisode {
                input,
                front: front.clone(),
                apply: Box::new({
                    let (history, namespace, ticket) =
                        (f.history.clone(), namespace.clone(), f.ticket.clone());
                    move || history.try_prove_closed_episode(&namespace, &ticket, &proof, revision)
                }),
                released: Box::new({
                    let (state, actor) = (shared.clone(), actor.clone());
                    move || {
                        actor.mark_completion_cleanup();
                        state.restart.global_active.fetch_sub(1, Ordering::SeqCst);
                    }
                }),
            }),
        )
        .await;
    assert!(released.removed_token.is_some());
    assert!(actor.is_completion_cleanup());
    assert_eq!(mailbox.snapshot().await.queue_depth(), 3);
    assert_eq!(
        mailbox
            .v2_request(|slot| slot.as_ref().ok_or("owner missing")?.episode_front())
            .await
            .unwrap(),
        front
    );

    let row_path = inflight::inflight_state_path(
        &inflight::inflight_runtime_root().unwrap(),
        &ProviderKind::Claude,
        channel,
    );
    let lock_path = row_path.with_extension("json.lock");
    std::fs::remove_file(&lock_path).unwrap();
    std::fs::create_dir(&lock_path).unwrap();
    let mut events = turn_completion_events::subscribe_turn_completion_events(&shared);
    for blocked in [true, false] {
        native_policy::reconcile(&mut entry, &shared).await;
        poll_within(
            async || {
                let progress = if blocked {
                    !native_policy::control_pending(&entry)
                } else {
                    native_policy::reconcile(&mut entry, &shared).await;
                    entry.phase == Phase::Finalized
                };
                progress
                    .then_some(())
                    .ok_or_else(|| "closed episode retry still pending".into())
            },
            WAIT_CAP,
            "closed episode live acknowledgement",
        )
        .await
        .unwrap();
        let receipt: String =
            sqlx::query_scalar("SELECT terminal_outcome FROM turns WHERE turn_id = $1")
                .bind(crate::db::turns::discord_turn_id(channel, key.user_msg_id))
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(receipt, "completed");
        let saved = f.history.native_settlement(&namespace, &f.ticket).unwrap();
        assert_eq!(saved.closed_episode_acked(), !blocked);
        assert!(saved.outcome.is_none());
        assert_eq!(row_path.is_file(), blocked);
        assert_eq!(
            entry.phase,
            if blocked {
                Phase::Pending
            } else {
                Phase::Finalized
            }
        );
        assert_eq!(entry.completion_admission.native_input, Some(!blocked));
        assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 1);
        if blocked {
            assert!(events.try_recv().is_err());
            std::fs::remove_dir(&lock_path).unwrap();
        }
    }
    assert!(events.try_recv().unwrap().queue_is_eligible());
    native_policy::reconcile(&mut entry, &shared).await;
    assert!(events.try_recv().is_err());

    let mut restarted = b2b_shared(Some(pool.clone()));
    Arc::get_mut(&mut restarted)
        .unwrap()
        .restart
        .current_generation = 2;
    stale_boot.restore(&restarted).await.unwrap();
    assert!(
        crate::services::discord::turn_finalizer::native_prepare::boot_ready(
            &restarted,
            key.channel_id,
        )
        .await
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn proved_before_crash_resumes_without_an_actor_and_reopening_acked_input_pg() {
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::{
        inflight,
        turn_finalizer::native_prepare::{BootInputs, boot_ready},
    };
    use serde_json::json;
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 9_284_051;
    let mut shared = b2b_shared(Some(pool.clone()));
    Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = 2;
    let namespace = format!("claude/{}", shared.token_hash);
    let f = Fixture::at_namespace(
        runtime.path().join("runtime/injected_frames.json"),
        channel,
        channel + 1,
        true,
        json!({"host":"herdr","owner":"fixture-pane","execution_nonce":"incarnation-1"}),
        &namespace,
    );
    let row = b2b_row(&f);
    let source = f.ticket.source.as_ref().unwrap();
    let proof = json!({"row":row,"file":source.file,"start":source.offset,"end":std::fs::metadata(&source.transcript).unwrap().len()});
    f.history
        .note_native_any_key(&namespace, &f.ticket)
        .unwrap();
    let revision = f
        .history
        .native_classification_revision_for_channel(channel)
        .unwrap();
    f.history
        .try_prove_closed_episode(&namespace, &f.ticket, &proof, revision)
        .unwrap();
    assert!(
        f.history
            .native_classification_for_channel(channel)
            .unwrap()
            .has_open_barrier
    );
    let root = runtime.path().join("runtime");
    let id = ChannelId::new(channel);
    BootInputs::prepare(&root, 2)
        .unwrap()
        .restore(&shared)
        .await
        .unwrap();
    let settlement = f.history.native_settlement(&namespace, &f.ticket).unwrap();
    assert!(settlement.closed_episode_acked() && settlement.outcome.is_none());
    assert!(boot_ready(&shared, id).await);
    assert!(inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel).is_none());
    assert!(
        !f.history
            .native_classification_for_channel(channel)
            .unwrap()
            .has_open_barrier
    );
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
    let mut next = b2b_shared(Some(pool.clone()));
    Arc::get_mut(&mut next).unwrap().restart.current_generation = 3;
    BootInputs::prepare(&root, 3)
        .unwrap()
        .restore(&next)
        .await
        .unwrap();
    assert!(boot_ready(&next, id).await);
    assert_eq!(
        f.history.native_settlement(&namespace, &f.ticket).unwrap(),
        settlement
    );
    pool.close().await;
    db.drop().await;
}
