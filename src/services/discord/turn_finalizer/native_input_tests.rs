use crate::services::discord::turn_finalizer::{
    CompletionAdmissionPlan, FinalizeContext, FinalizeOutcome, TerminalEvent, TurnKey,
    actor_state::LedgerEntry,
    terminal_handler::{NativeAdmission, NativeCleanup, NativePrepared},
};
use crate::services::discord::{SharedData, inflight::RelayOwnerKind};
use crate::services::provider::{CancelToken, ProviderKind};
use poise::serenity_prelude::ChannelId;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::services::tui_input::human_frame::history::v2::{
    native::Disposition, native_support::Fixture,
};
use crate::services::tui_o::shadow::{ShadowProvider, SourceBinding, SourceId};
use crate::services::tui_o::writer::input_facts::native::{
    Observation, Projection, registrations_fingerprint,
};

#[test]
fn native_8148_b2_typed_admission_refuses_stale_stamp_source_and_actor() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    std::fs::create_dir_all(runtime.path().join("runtime")).unwrap();
    let dir = tempfile::tempdir_in(runtime.path().join("runtime")).unwrap();
    let f = Fixture::at(dir.path().join("frames.json"), 8148990, true);
    let source = f.ticket.source.as_ref().unwrap();
    let episode = f.ticket.owning_episode.as_ref().unwrap();
    let actor = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        episode.turn_nonce.clone(),
    )));
    let key = TurnKey::new(
        ChannelId::new(f.ticket.channel_id),
        episode.user_message_id,
        episode.generation,
    )
    .with_episode_nonce(Some(&episode.turn_nonce));
    let binding = SourceBinding {
        channel_id: f.ticket.channel_id,
        provider: ShadowProvider::Claude,
        source: SourceId {
            session_id: source.session_id.clone(),
            path: source.transcript.clone(),
            dev: source.file[0],
            ino: source.file[1],
        },
    };
    let rows = [
        serde_json::json!({"type":"user","uuid":"own","sessionId":"native","message":{"content":"한국어 원본 입력"}}),
        serde_json::json!({"type":"system","subtype":"turn_duration"}),
    ];
    std::fs::write(
        &source.transcript,
        rows.iter().map(|r| format!("{r}\n")).collect::<String>(),
    )
    .unwrap();
    let mut facts =
        crate::services::tui_o::writer::input_facts::InputFacts::open(binding.clone()).unwrap();
    facts.observe_native().unwrap();
    facts.poll(u64::MAX).unwrap();
    let batch = Observation {
        devices: Vec::new(),
        receipts: Vec::new(),
        terminal: None,
        binding,
        generation: 3,
        binding_seq: 4,
        revision: 5,
        through: facts.observation_progress().0,
        registrations_fingerprint:
            crate::services::tui_o::writer::input_facts::native::registrations_fingerprint(
                &f.history.native_evidence_registrations_for_test().unwrap(),
            )
            .unwrap(),
        evidence: facts
            .native_evidence(&f.history.native_evidence_registrations_for_test().unwrap())
            .unwrap(),
    };
    assert_eq!(batch.evidence.len(), 1);
    let admitted = NativeAdmission::capture(
        &batch,
        &batch,
        0,
        &source.target,
        key,
        Some(&actor),
        Some(&actor),
    )
    .unwrap();
    assert_eq!(admitted.evidence, batch.evidence[0]);
    assert!(Arc::ptr_eq(&admitted.cleanup.unwrap().1, &actor));
    let mut stale = Vec::new();
    let mut changed = batch.clone();
    changed.registrations_fingerprint.push_str("stale");
    stale.push(changed);
    let mut changed = batch.clone();
    changed.generation += 1;
    stale.push(changed);
    let mut changed = batch.clone();
    changed.binding_seq += 1;
    stale.push(changed);
    let mut changed = batch.clone();
    changed.revision += 1;
    stale.push(changed);
    let mut changed = batch.clone();
    changed.through += 1;
    stale.push(changed);
    let mut changed = batch.clone();
    changed.binding.source.ino += 1;
    stale.push(changed);
    for changed in stale {
        assert!(
            NativeAdmission::capture(
                &batch,
                &changed,
                0,
                &source.target,
                key,
                Some(&actor),
                Some(&actor)
            )
            .is_err()
        );
    }
    let successor = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        episode.turn_nonce.clone(),
    )));
    assert!(
        NativeAdmission::capture(
            &batch,
            &batch,
            0,
            &source.target,
            key,
            Some(&actor),
            Some(&successor)
        )
        .is_err()
    );
    assert!(
        NativeAdmission::capture(&batch, &batch, 0, &source.target, key, None, Some(&actor))
            .is_err()
    );
    let mut wrong = batch.clone();
    wrong.evidence[0].ticket.source.as_mut().unwrap().target["execution_nonce"] =
        "successor".into();
    assert!(
        NativeAdmission::capture(
            &wrong,
            &wrong,
            0,
            &source.target,
            key,
            Some(&actor),
            Some(&actor)
        )
        .is_err()
    );
    let mut target = source.target.clone();
    target["execution_nonce"] = "successor".into();
    assert!(
        NativeAdmission::capture(&batch, &batch, 0, &target, key, Some(&actor), Some(&actor))
            .is_err()
    );
    let mut broken = batch.clone();
    broken.evidence[0].closer_range.as_mut().unwrap().0 = 0;
    assert!(
        NativeAdmission::capture(
            &broken,
            &broken,
            0,
            &source.target,
            key,
            Some(&actor),
            Some(&actor)
        )
        .is_err()
    );
    let before = std::fs::read(dir.path().join("frames.json")).unwrap();
    for disposition in [Disposition::Executed, Disposition::WithdrawnNotExecuted] {
        let mut follower = batch.clone();
        let evidence = &mut follower.evidence[0];
        evidence.ticket.owning_episode = None;
        evidence.disposition = disposition.clone();
        if disposition == Disposition::WithdrawnNotExecuted {
            evidence.run = None;
            evidence.range = (0, batch.through);
            evidence.membership_range = None;
            evidence.membership_row = None;
            evidence.closer_range = None;
        }
        let preview = NativeAdmission::capture(
            &follower,
            &follower,
            0,
            &source.target,
            key,
            Some(&actor),
            Some(&actor),
        )
        .unwrap();
        assert!(
            preview.cleanup.is_none(),
            "follower has result authority only"
        );
        assert_eq!(preview.evidence.disposition, disposition);
    }
    assert_eq!(
        std::fs::read(dir.path().join("frames.json")).unwrap(),
        before,
        "admission remains inactive"
    );
    assert!(!actor.cancelled.load(std::sync::atomic::Ordering::Relaxed));
}

fn b2b_shared(pool: Option<sqlx::PgPool>) -> Arc<SharedData> {
    let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(pool);
    Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = 1;
    shared
}

async fn b2b_submit(
    shared: &Arc<SharedData>,
    work: NativeCleanup,
    history: &crate::services::tui_input::human_frame::history::v2::Registry,
) -> Result<bool, String> {
    adk_test_support::test_support::wait::await_within(
        shared
            .turn_finalizer
            .submit_native(work, history.clone(), shared.clone()),
        adk_test_support::test_support::wait::WAIT_CAP,
    )
    .await
}

fn b2b_batch(f: &Fixture) -> Observation {
    let source = f.ticket.source.as_ref().unwrap();
    let rows = [
        serde_json::json!({"type":"user","uuid":"own","sessionId":"native","message":{"content":"한국어 원본 입력"}}),
        serde_json::json!({"type":"system","subtype":"turn_duration"}),
    ];
    std::fs::write(
        &source.transcript,
        rows.iter().map(|r| format!("{r}\n")).collect::<String>(),
    )
    .unwrap();
    b2b_observation(f, 0)
}

fn b2b_observation(f: &Fixture, opener: u64) -> Observation {
    let source = f.ticket.source.as_ref().unwrap();
    assert_eq!(
        f.history.receipt(
            "native-fixture",
            &f.ticket.key,
            (
                &source.transcript,
                opener,
                "user",
                Some("own"),
                "한국어 원본 입력"
            )
        ),
        Some(true)
    );
    let binding = SourceBinding {
        channel_id: f.ticket.channel_id,
        provider: ShadowProvider::Claude,
        source: SourceId {
            session_id: source.session_id.clone(),
            path: source.transcript.clone(),
            dev: source.file[0],
            ino: source.file[1],
        },
    };
    let bytes = std::fs::read(&source.transcript).unwrap();
    let hash = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&bytes));
    let through = bytes.len() as u64;
    let registrations = f.history.native_evidence_registrations_for_test().unwrap();
    // The test-support fold reads a strict interrupt as a foreign prompt; production does not.
    let (_, projection) = Projection::reopen(binding.clone(), through, &hash).unwrap();
    let evidence = projection
        .unwrap()
        .analyze(&registrations)
        .unwrap()
        .evidence;
    Observation {
        devices: Vec::new(),
        receipts: Vec::new(),
        terminal: None,
        binding,
        generation: 3,
        binding_seq: 4,
        revision: 5,
        through,
        registrations_fingerprint: registrations_fingerprint(&registrations).unwrap(),
        evidence,
    }
}

fn b2b_row(f: &Fixture) -> crate::services::discord::inflight::InflightTurnState {
    let episode = f.ticket.owning_episode.as_ref().unwrap();
    let source = f.ticket.source.as_ref().unwrap();
    let mut row = crate::services::discord::inflight::InflightTurnState::new(
        ProviderKind::Claude,
        f.ticket.channel_id,
        None,
        7,
        episode.user_message_id,
        episode.user_message_id,
        "original".into(),
        Some(source.session_id.clone()),
        Some("fixture-pane".into()),
        Some(source.transcript.display().to_string()),
        None,
        0,
    );
    row.turn_nonce = Some(episode.turn_nonce.clone());
    row.born_generation = episode.generation;
    row.hosted_execution_nonce = Some("incarnation-1".into());
    crate::services::discord::inflight::save_inflight_state(&row).unwrap();
    crate::services::discord::inflight::load_inflight_state(
        &ProviderKind::Claude,
        f.ticket.channel_id,
    )
    .unwrap()
}

async fn b2b_active(f: &Fixture, shared: &Arc<SharedData>) -> (TurnKey, Arc<CancelToken>) {
    let episode = f.ticket.owning_episode.as_ref().unwrap();
    let key = TurnKey::new(
        ChannelId::new(f.ticket.channel_id),
        episode.user_message_id,
        episode.generation,
    )
    .with_episode_nonce(Some(&episode.turn_nonce));
    let actor = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        episode.turn_nonce.clone(),
    )));
    shared
        .mailbox(key.channel_id)
        .restore_active_turn(
            actor.clone(),
            serenity::model::id::UserId::new(7),
            serenity::model::id::MessageId::new(key.user_msg_id),
        )
        .await;
    shared
        .restart
        .global_active
        .store(1, std::sync::atomic::Ordering::SeqCst);
    (key, actor)
}

#[tokio::test]
async fn native_8148_b2b_cleanup_retries_row_error_without_second_release_or_early_wake() {
    use crate::services::discord::inflight;
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    std::fs::create_dir_all(runtime.path().join("runtime")).unwrap();
    let dir = tempfile::tempdir_in(runtime.path().join("runtime")).unwrap();
    let f = Fixture::at(dir.path().join("frames.json"), 8148911, true);
    let shared = b2b_shared(None);
    let (key, actor) = b2b_active(&f, &shared).await;
    let row = b2b_row(&f);
    let path = inflight::inflight_state_path(
        &inflight::inflight_runtime_root().unwrap(),
        &ProviderKind::Claude,
        key.channel_id.get(),
    );
    let bytes = std::fs::read(&path).unwrap();
    let mut events =
        crate::services::discord::turn_completion_events::subscribe_turn_completion_events(&shared);
    let prepared = NativePrepared::capture(
        &f.history,
        "native-fixture",
        f.ticket.clone(),
        key,
        Some(actor.clone()),
        &shared,
    )
    .await
    .unwrap();
    let batch = b2b_batch(&f);
    let target = &f.ticket.source.as_ref().unwrap().target;
    assert!(
        prepared
            .admit(&batch, &batch, 0, target, &f.history, &shared)
            .await
            .is_err(),
        "no-key must remain original"
    );
    assert!(
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .outcome
            .is_none()
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    prepared.any_key(&f.history).unwrap();
    let cleanup = prepared
        .admit(&batch, &batch, 0, target, &f.history, &shared)
        .await
        .unwrap();
    std::fs::write(&path, b"{corrupt row").unwrap();
    assert!(
        b2b_submit(&shared, cleanup.clone(), &f.history)
            .await
            .is_err()
    );
    assert!(Arc::ptr_eq(
        shared
            .mailbox(key.channel_id)
            .snapshot()
            .await
            .cancel_token
            .as_ref()
            .unwrap(),
        &actor
    ));
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 1);
    assert!(
        !actor.cancelled.load(Ordering::SeqCst),
        "native release is neutral"
    );
    assert!(events.try_recv().is_err(), "row error must withhold wake");
    let pending = f
        .history
        .native_settlement("native-fixture", &f.ticket)
        .unwrap();
    assert!(pending.outcome.is_some());
    assert!(!pending.cleanup_complete);
    assert_eq!(std::fs::read(&path).unwrap(), b"{corrupt row");
    std::fs::write(&path, bytes).unwrap();
    // Replay a crash after the exact lease step, before its row and wake steps.
    let released = adk_test_support::test_support::wait::await_within(
        crate::services::discord::mailbox_finish::mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion(
            &shared, &ProviderKind::Claude, key.channel_id,
            serenity::model::id::MessageId::new(key.user_msg_id),
            actor.turn_nonce().map(str::to_owned), cleanup.started_before, Some(actor.clone()),
        ), adk_test_support::test_support::wait::WAIT_CAP,
    ).await;
    assert!(
        released
            .removed_token
            .as_ref()
            .is_some_and(|removed| Arc::ptr_eq(removed, &actor))
    );
    assert!(released.persistence_error.is_none());
    actor.mark_completion_cleanup();
    assert!(crate::services::discord::saturating_decrement_global_active(&shared));
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
    assert!(
        crate::services::discord::turn_finalizer::episode::claim_normal_episode(
            &shared,
            &ProviderKind::Claude,
            key,
            true,
            Some(actor.clone())
        )
        .await
        .is_err(),
        "the old exact-actor claim cannot resume a released lease's row debt"
    );
    assert!(path.exists());
    assert!(
        b2b_submit(&shared, cleanup.clone(), &f.history)
            .await
            .unwrap()
    );
    assert!(!path.exists());
    assert!(events.try_recv().unwrap().queue_is_eligible());
    assert!(
        b2b_submit(&shared, cleanup.clone(), &f.history)
            .await
            .unwrap()
    );
    assert!(events.try_recv().is_err());
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
    let done = f
        .history
        .native_settlement("native-fixture", &f.ticket)
        .unwrap();
    assert!(done.cleanup_complete);
    assert_eq!(
        done.outcome.unwrap().extra["native_proof"]["ticket"],
        serde_json::to_value(&f.ticket).unwrap()
    );
    assert_eq!(row.turn_nonce.as_deref(), actor.turn_nonce());
}

#[tokio::test]
async fn native_8148_b2b_same_nonce_successor_actor_and_row_are_preserved() {
    use crate::services::discord::inflight;
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    std::fs::create_dir_all(runtime.path().join("runtime")).unwrap();
    let dir = tempfile::tempdir_in(runtime.path().join("runtime")).unwrap();
    let f = Fixture::at(dir.path().join("frames.json"), 8148912, true);
    let shared = b2b_shared(None);
    let (key, actor) = b2b_active(&f, &shared).await;
    b2b_row(&f);
    let prepared = NativePrepared::capture(
        &f.history,
        "native-fixture",
        f.ticket.clone(),
        key,
        Some(actor.clone()),
        &shared,
    )
    .await
    .unwrap();
    prepared.any_key(&f.history).unwrap();
    let batch = b2b_batch(&f);
    let target = &f.ticket.source.as_ref().unwrap().target;
    let cleanup = prepared
        .admit(&batch, &batch, 0, target, &f.history, &shared)
        .await
        .unwrap();
    let successor = Arc::new(CancelToken::from_persisted_turn_nonce(
        actor.turn_nonce().map(str::to_owned),
    ));
    shared
        .mailbox(key.channel_id)
        .restore_active_turn(
            successor.clone(),
            serenity::model::id::UserId::new(7),
            serenity::model::id::MessageId::new(key.user_msg_id),
        )
        .await;
    let path = inflight::inflight_state_path(
        &inflight::inflight_runtime_root().unwrap(),
        &ProviderKind::Claude,
        key.channel_id.get(),
    );
    let before = std::fs::read(&path).unwrap();
    assert!(
        prepared
            .admit(&batch, &batch, 0, target, &f.history, &shared)
            .await
            .is_err()
    );
    assert!(
        !b2b_submit(&shared, cleanup.clone(), &f.history)
            .await
            .unwrap()
    );
    assert!(Arc::ptr_eq(
        shared
            .mailbox(key.channel_id)
            .snapshot()
            .await
            .cancel_token
            .as_ref()
            .unwrap(),
        &successor
    ));
    assert_eq!(std::fs::read(path).unwrap(), before);
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 1);
    assert!(
        !f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .cleanup_complete
    );
}

#[tokio::test]
async fn native_8148_b2b_follower_withdrawal_outbox_retry_and_full_ticket_dedupe_pg() {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    std::fs::create_dir_all(runtime.path().join("runtime")).unwrap();
    let dir = tempfile::tempdir_in(runtime.path().join("runtime")).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    {
        let shared = b2b_shared(Some(pool.clone()));
        let parent = Fixture::at(dir.path().join("parent.json"), 8148913, true);
        let (key, parent_actor) = b2b_active(&parent, &shared).await;
        b2b_row(&parent);
        let root = crate::services::discord::inflight::inflight_runtime_root().unwrap();
        let path = crate::services::discord::inflight::inflight_state_path(
            &root,
            &ProviderKind::Claude,
            key.channel_id.get(),
        );
        let before = std::fs::read(&path).unwrap();
        let mut events =
            crate::services::discord::turn_completion_events::subscribe_turn_completion_events(
                &shared,
            );
        for n in 0..2 {
            let f = Fixture::at(
                dir.path().join(format!("follower-{n}.json")),
                key.channel_id.get(),
                false,
            );
            let prepared = NativePrepared::capture(
                &f.history,
                "native-fixture",
                f.ticket.clone(),
                TurnKey::new(key.channel_id, key.user_msg_id, 1),
                None,
                &shared,
            )
            .await
            .unwrap();
            assert!(
                NativePrepared::capture(
                    &f.history,
                    "native-fixture",
                    f.ticket.clone(),
                    key,
                    Some(parent_actor.clone()),
                    &shared
                )
                .await
                .is_err()
            );
            prepared.any_key(&f.history).unwrap();
            let mut batch = b2b_batch(&f);
            let proof = &mut batch.evidence[0];
            proof.disposition = Disposition::WithdrawnNotExecuted;
            proof.run = None;
            proof.membership_range = None;
            proof.membership_row = None;
            proof.closer_range = None;
            let target = &f.ticket.source.as_ref().unwrap().target;
            let cleanup = prepared
                .admit(&batch, &batch, 0, target, &f.history, &shared)
                .await
                .unwrap();
            let unavailable = b2b_shared(None);
            assert!(
                b2b_submit(&unavailable, cleanup.clone(), &f.history)
                    .await
                    .is_err()
            );
            assert!(
                !f.history
                    .native_settlement("native-fixture", &f.ticket)
                    .unwrap()
                    .withdrawal_notice
            );
            for _ in 0..2 {
                assert!(
                    b2b_submit(&shared, cleanup.clone(), &f.history)
                        .await
                        .unwrap()
                );
            }
            let done = f
                .history
                .native_settlement("native-fixture", &f.ticket)
                .unwrap();
            assert!(done.withdrawal_notice && done.cleanup_complete);
            assert_eq!(std::fs::read(&path).unwrap(), before);
            assert!(Arc::ptr_eq(
                shared
                    .mailbox(key.channel_id)
                    .snapshot()
                    .await
                    .cancel_token
                    .as_ref()
                    .unwrap(),
                &parent_actor
            ));
            assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 1);
            assert!(events.try_recv().is_err());
        }
        let count:i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox WHERE target=$1 AND source='retained_input_notice'")
            .bind(format!("channel:{}",key.channel_id)).fetch_one(&pool).await.unwrap();
        assert_eq!(
            count, 2,
            "different full tickets on one channel each owe a notice"
        );
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_b2b_row_replacement_and_cutoff_keep_cleanup_debt() {
    use crate::services::discord::inflight;
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    std::fs::create_dir_all(runtime.path().join("runtime")).unwrap();
    let dir = tempfile::tempdir_in(runtime.path().join("runtime")).unwrap();
    for (n, replacement) in [false, true].into_iter().enumerate() {
        let f = Fixture::at(
            dir.path().join(format!("frames-{n}.json")),
            8148920 + n as u64,
            true,
        );
        let shared = b2b_shared(None);
        let before_claim = std::time::Instant::now();
        let (key, actor) = b2b_active(&f, &shared).await;
        let row = b2b_row(&f);
        let path = inflight::inflight_state_path(
            &inflight::inflight_runtime_root().unwrap(),
            &ProviderKind::Claude,
            key.channel_id.get(),
        );
        let prepared = NativePrepared::capture(
            &f.history,
            "native-fixture",
            f.ticket.clone(),
            key,
            Some(actor.clone()),
            &shared,
        )
        .await
        .unwrap();
        prepared.any_key(&f.history).unwrap();
        let batch = b2b_batch(&f);
        let target = &f.ticket.source.as_ref().unwrap().target;
        let mut cleanup = prepared
            .admit(&batch, &batch, 0, target, &f.history, &shared)
            .await
            .unwrap();
        if replacement {
            let mut successor = row;
            successor.hosted_execution_nonce = Some("replacement-incarnation".into());
            inflight::save_inflight_state(&successor).unwrap();
        } else {
            cleanup.started_before = before_claim;
        }
        let bytes = std::fs::read(&path).unwrap();
        let mut events =
            crate::services::discord::turn_completion_events::subscribe_turn_completion_events(
                &shared,
            );
        assert!(!b2b_submit(&shared, cleanup, &f.history).await.unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert!(
            !f.history
                .native_settlement("native-fixture", &f.ticket)
                .unwrap()
                .cleanup_complete
        );
        assert!(events.try_recv().is_err());
        assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 1);
        assert!(Arc::ptr_eq(
            shared
                .mailbox(key.channel_id)
                .snapshot()
                .await
                .cancel_token
                .as_ref()
                .unwrap(),
            &actor
        ));
    }
}

#[tokio::test]
async fn native_8148_b2b_cleanup_ack_requires_exact_result_ticket_and_notice() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    std::fs::create_dir_all(runtime.path().join("runtime")).unwrap();
    let dir = tempfile::tempdir_in(runtime.path().join("runtime")).unwrap();
    let f = Fixture::at(dir.path().join("frames.json"), 8148922, false);
    let outcome = Fixture::outcome(Disposition::WithdrawnNotExecuted);
    assert!(
        f.history
            .ack_native_cleanup("native-fixture", &f.ticket, &outcome)
            .is_err()
    );
    f.history
        .record_native_outcome("native-fixture", &f.ticket, &outcome)
        .unwrap();
    assert!(
        f.history
            .ack_native_cleanup("native-fixture", &f.ticket, &outcome)
            .is_err()
    );
    f.history
        .ack_native_withdrawal_notice("native-fixture", &f.ticket)
        .unwrap();
    let bytes = std::fs::read(dir.path().join("frames.json")).unwrap();
    let mut changed = f.ticket.clone();
    changed.extra.insert("foreign".into(), true.into());
    assert!(
        f.history
            .ack_native_cleanup("native-fixture", &changed, &outcome)
            .is_err()
    );
    let mut changed_outcome = outcome.clone();
    changed_outcome
        .extra
        .insert("foreign_proof".into(), true.into());
    assert!(
        f.history
            .ack_native_cleanup("native-fixture", &f.ticket, &changed_outcome)
            .is_err()
    );
    assert!(
        f.history
            .note_native_any_key("native-fixture", &f.ticket)
            .is_err()
    );
    assert_eq!(
        std::fs::read(dir.path().join("frames.json")).unwrap(),
        bytes
    );
    assert!(
        f.history
            .ack_native_cleanup("native-fixture", &f.ticket, &outcome)
            .unwrap()
    );
    assert!(
        !f.history
            .ack_native_cleanup("native-fixture", &f.ticket, &outcome)
            .unwrap()
    );
}

#[tokio::test]
async fn native_8148_2a_receipt_version_rejects_old_candidate_and_transaction() {
    use crate::services::discord::turn_presence::activity::native_input::Reader;
    use crate::services::tui_input::human_frame::history::v2::native::Outcome;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    std::fs::create_dir_all(runtime.path().join("runtime")).unwrap();
    let dir = tempfile::tempdir_in(runtime.path().join("runtime")).unwrap();
    let f = Fixture::at(dir.path().join("frames.json"), 8148950, false);
    let source = f.ticket.source.as_ref().unwrap();
    let shared = b2b_shared(None);
    let key = TurnKey::new(
        ChannelId::new(f.ticket.channel_id),
        f.ticket.channel_id + 1,
        1,
    );
    let prepared = NativePrepared::capture(
        &f.history,
        "native-fixture",
        f.ticket.clone(),
        key,
        None,
        &shared,
    )
    .await
    .unwrap();
    prepared.any_key(&f.history).unwrap();
    let rows = [
        serde_json::json!({"type":"queue-operation","operation":"enqueue","content":"한국어 원본 입력"}),
        serde_json::json!({"type":"queue-operation","operation":"dequeue"}),
        serde_json::json!({"type":"user","uuid":"one","sessionId":"native","message":{"content":"한국어 원본 입력"}}),
        serde_json::json!({"type":"system","subtype":"turn_duration"}),
    ];
    std::fs::write(
        &source.transcript,
        rows.iter().map(|r| format!("{r}\n")).collect::<String>(),
    )
    .unwrap();
    let binding = SourceBinding {
        channel_id: f.ticket.channel_id,
        provider: ShadowProvider::Claude,
        source: SourceId {
            session_id: source.session_id.clone(),
            path: source.transcript.clone(),
            dev: source.file[0],
            ino: source.file[1],
        },
    };
    let mut reader = Reader::new(binding, f.history.clone());
    let old = reader.poll(u64::MAX).unwrap().unwrap();
    assert_eq!(old.evidence.len(), 1);
    assert_eq!(old.evidence[0].membership_row.as_deref(), Some("one"));
    let unconfirmed = prepared
        .admit(&old, &old, 0, &source.target, &f.history, &shared)
        .await
        .unwrap();
    assert!(
        b2b_submit(&shared, unconfirmed, &f.history).await.is_err(),
        "Executed waits for a confirmed receipt"
    );
    assert!(
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .outcome
            .is_none()
    );
    assert_eq!(
        f.history.receipt(
            "native-fixture",
            &f.ticket.key,
            (
                &source.transcript,
                0,
                "user",
                Some("two"),
                "한국어 원본 입력"
            )
        ),
        Some(true)
    );
    assert!(
        prepared
            .admit(&old, &old, 0, &source.target, &f.history, &shared)
            .await
            .is_err(),
        "unchanged transcript stamp must not borrow the old receipt set"
    );
    let withdrawn = Outcome {
        disposition: Disposition::WithdrawnNotExecuted,
        range: Some([old.evidence[0].range.0, old.evidence[0].range.1]),
        extra: Default::default(),
    };
    assert!(
        f.history
            .record_native_outcome_at_stamp(
                "native-fixture",
                &f.ticket,
                &withdrawn,
                &old.registrations_fingerprint
            )
            .is_err(),
        "writer rechecks under the publication lock"
    );
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&source.transcript)
        .unwrap();
    writeln!(file,"{}",serde_json::json!({"type":"user","uuid":"two","sessionId":"native","message":{"content":"한국어 원본 입력"}})).unwrap();
    writeln!(
        file,
        "{}",
        serde_json::json!({"type":"system","subtype":"turn_duration"})
    )
    .unwrap();
    let current = reader.poll(u64::MAX).unwrap().unwrap();
    assert_eq!(current.evidence.len(), 1);
    assert_eq!(current.evidence[0].membership_row.as_deref(), Some("two"));
    let work = prepared
        .admit(&current, &current, 0, &source.target, &f.history, &shared)
        .await
        .unwrap();
    assert!(b2b_submit(&shared, work, &f.history).await.unwrap());
    assert_eq!(
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .outcome
            .unwrap()
            .extra["native_proof"]["membership_row"],
        "two"
    );
}

#[test]
fn native_8148_b2b2_runtime_witness_rejects_nonce_aba_under_row_lock() {
    use crate::services::discord::inflight;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::at(runtime.path().join("runtime/frames.json"), 8148964, true);
    let captured = b2b_row(&f);
    let path = inflight::inflight_state_path(
        &inflight::inflight_runtime_root().unwrap(),
        &ProviderKind::Claude,
        captured.channel_id,
    );
    let mut replacement = captured.clone();
    replacement.hosted_execution_nonce = Some("successor-execution".into());
    let bytes = serde_json::to_vec(&replacement).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let (outcome, detail) = inflight::GuardedClearOutcome::for_native_snapshot_with_detail(
        &ProviderKind::Claude,
        &captured,
        false,
    );
    assert_eq!(outcome, inflight::GuardedClearOutcome::UserMsgMismatch);
    assert_eq!(detail.reason, "native_runtime_changed");
    assert_eq!(std::fs::read(path).unwrap(), bytes);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_8148_b2b2_registered_scope_rejects_legacy_completion_and_body() {
    use crate::services::discord::turn_finalizer::native_prepare::Handle;
    use crate::services::discord::{inflight, turn_bridge::native_input};
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::at(runtime.path().join("runtime/frames.json"), 8148965, true);
    let shared = b2b_shared(None);
    let (key, actor) = b2b_active(&f, &shared).await;
    let row = b2b_row(&f);
    let bytes = std::fs::read(inflight::inflight_state_path(
        &inflight::inflight_runtime_root().unwrap(),
        &ProviderKind::Claude,
        key.channel_id.get(),
    ))
    .unwrap();
    shared.turn_finalizer.register_start(
        key,
        ProviderKind::Claude,
        crate::services::discord::inflight::RelayOwnerKind::Watcher,
        &shared,
    );
    let prepared = Handle::prepare(
        &shared,
        key,
        Some(actor.clone()),
        f.history.clone(),
        "native-fixture".into(),
        f.ticket.clone(),
    )
    .await
    .unwrap();
    assert_eq!(
        native_input::state(&shared, &ProviderKind::Claude, &row, &actor).await,
        native_input::State::Pending
    );
    assert!(native_input::neutral_exit(&shared, &ProviderKind::Claude, &row, &actor).await);
    let mut body = "foreign turn before our membership".to_string();
    assert!(
        native_input::reject_legacy_body(&shared, &ProviderKind::Claude, &row, &actor, &mut body)
            .await
    );
    assert!(body.is_empty());
    for event in [
        TerminalEvent::Complete,
        TerminalEvent::GateTimeout {
            pane_quiescent: Some(true),
        },
    ] {
        let outcome = shared
            .turn_finalizer
            .submit_terminal(
                key,
                ProviderKind::Claude,
                event,
                FinalizeContext::watcher(),
                shared.clone(),
            )
            .await;
        assert!(matches!(outcome, FinalizeOutcome::Deferred));
    }
    let other = CancelToken::from_persisted_turn_nonce(actor.turn_nonce().map(str::to_string));
    assert_eq!(
        native_input::state(&shared, &ProviderKind::Claude, &row, &other).await,
        native_input::State::Legacy
    );
    assert!(!native_input::neutral_exit(&shared, &ProviderKind::Claude, &row, &other).await);
    assert!(Arc::ptr_eq(
        shared
            .mailbox(key.channel_id)
            .snapshot()
            .await
            .cancel_token
            .as_ref()
            .unwrap(),
        &actor
    ));
    assert_eq!(
        std::fs::read(inflight::inflight_state_path(
            &inflight::inflight_runtime_root().unwrap(),
            &ProviderKind::Claude,
            key.channel_id.get()
        ))
        .unwrap(),
        bytes
    );
    actor.mark_completion_cleanup();
    assert_eq!(
        native_input::state(&shared, &ProviderKind::Claude, &row, &actor).await,
        native_input::State::Settled
    );
    drop(prepared);
}

#[test]
fn native_8148_b2b2_native_admission_waits_for_input_not_delivery() {
    let mut admission =
        crate::services::discord::turn_finalizer::completion_admission::CompletionAdmission::new(
            CompletionAdmissionPlan::AfterTerminalProjectionAndDispositionSettled,
        );
    admission.native_input = Some(false);
    admission.note_mailbox_released();
    admission.note_terminal_projection_settled(true);
    admission.note_terminal_disposition_settled(true);
    admission.operator_released = true;
    assert!(
        !admission.claim_queue_eligible(),
        "delivery or operator permission cannot skip native row cleanup"
    );
    admission.native_input = Some(true);
    admission.terminal_projection_allows_queue = false;
    admission.terminal_disposition_allows_queue = false;
    assert!(
        admission.claim_queue_eligible(),
        "native lifecycle admission does not claim provider delivery"
    );
    assert!(!admission.claim_queue_eligible());
}

async fn s2_primary(
    f: &Fixture,
    shared: &Arc<SharedData>,
) -> (TurnKey, Arc<CancelToken>, NativeCleanup) {
    let (key, actor) = b2b_active(f, shared).await;
    b2b_row(f);
    let prepared = NativePrepared::capture(
        &f.history,
        "native-fixture",
        f.ticket.clone(),
        key,
        Some(actor.clone()),
        shared,
    )
    .await
    .unwrap();
    prepared.any_key(&f.history).unwrap();
    let batch = b2b_batch(f);
    let cleanup = prepared
        .admit(
            &batch,
            &batch,
            0,
            &f.ticket.source.as_ref().unwrap().target,
            &f.history,
            shared,
        )
        .await
        .unwrap();
    (key, actor, cleanup)
}

async fn s2_withdraw(f: &Fixture, shared: &Arc<SharedData>) -> NativeCleanup {
    let prepared = NativePrepared::capture(
        &f.history,
        "native-fixture",
        f.ticket.clone(),
        TurnKey::new(
            ChannelId::new(f.ticket.channel_id),
            f.ticket.channel_id + 1,
            1,
        ),
        None,
        shared,
    )
    .await
    .unwrap();
    prepared.any_key(&f.history).unwrap();
    let mut batch = b2b_batch(f);
    let evidence = &mut batch.evidence[0];
    evidence.disposition = Disposition::WithdrawnNotExecuted;
    evidence.run = None;
    evidence.membership_range = None;
    evidence.membership_row = None;
    evidence.closer_range = None;
    prepared
        .admit(
            &batch,
            &batch,
            0,
            &f.ticket.source.as_ref().unwrap().target,
            &f.history,
            shared,
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn native_8148_s2_row_start_and_offset_guard_keep_owned_lease() {
    use crate::services::discord::inflight;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    for (n, field) in ["started_at", "turn_start_offset"].into_iter().enumerate() {
        let f = Fixture::at(
            runtime.path().join(format!("runtime/row-{n}.json")),
            8148970 + n as u64,
            true,
        );
        let shared = b2b_shared(None);
        let (key, actor, cleanup) = s2_primary(&f, &shared).await;
        let path = inflight::inflight_state_path(
            &inflight::inflight_runtime_root().unwrap(),
            &ProviderKind::Claude,
            f.ticket.channel_id,
        );
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        if field == "started_at" {
            value[field] = "2000-01-01T00:00:00Z".into();
        } else {
            value[field] = 900.into();
        }
        let bytes = serde_json::to_vec(&value).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        assert!(
            !b2b_submit(&shared, cleanup, &f.history).await.unwrap(),
            "{field}"
        );
        assert_eq!(std::fs::read(path).unwrap(), bytes);
        assert!(Arc::ptr_eq(
            shared
                .mailbox(key.channel_id)
                .snapshot()
                .await
                .cancel_token
                .as_ref()
                .unwrap(),
            &actor
        ));
        assert_eq!(
            shared
                .restart
                .global_active
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }
}

#[tokio::test]
async fn native_8148_s2_bound_ticket_rejects_episode_extra_and_source_without_writes() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    for (n, field) in ["episode", "extra", "source"].into_iter().enumerate() {
        let path = runtime.path().join(format!("runtime/ticket-{n}.json"));
        let f = Fixture::at(path.clone(), 8148973 + n as u64, true);
        let shared = b2b_shared(None);
        let (key, actor) = b2b_active(&f, &shared).await;
        b2b_row(&f);
        let prepared = NativePrepared::capture(
            &f.history,
            "native-fixture",
            f.ticket.clone(),
            key,
            Some(actor),
            &shared,
        )
        .await
        .unwrap();
        let batch = b2b_batch(&f);
        let mut value = f.history.json().unwrap();
        let ticket = &mut value["live"][0]["registration"]["native_settlement"]["ticket"];
        match field {
            "episode" => ticket["owning_episode"]["turn_nonce"] = "other-episode".into(),
            "extra" => ticket["future"] = true.into(),
            _ => ticket["source"]["binding_watermark"] = "changed-valid-binding".into(),
        }
        let coherent_source = ticket["source"].clone();
        if field == "source" {
            value["live"][0]["registration"]["source"] = coherent_source;
        }
        let bytes = serde_json::to_vec(&value).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        if field == "source" {
            let updated = f
                .history
                .native_ticket("native-fixture", &f.ticket.key)
                .unwrap();
            updated
                .source
                .as_ref()
                .unwrap()
                .validate(&updated.key)
                .unwrap();
        }
        assert!(prepared.any_key(&f.history).is_err(), "{field}");
        assert!(
            prepared
                .admit(
                    &batch,
                    &batch,
                    0,
                    &f.ticket.source.as_ref().unwrap().target,
                    &f.history,
                    &shared
                )
                .await
                .is_err(),
            "{field}"
        );
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
}

#[tokio::test]
async fn native_8148_s2_persistence_error_keeps_row_and_wake_debt() {
    use crate::services::discord::{inflight, runtime_store};
    use crate::services::turn_orchestrator::{Intervention, InterventionMode};
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::at(
        runtime.path().join("runtime/persistence.json"),
        8148976,
        true,
    );
    let shared = b2b_shared(None);
    let (key, actor, cleanup) = s2_primary(&f, &shared).await;
    let persistence = crate::services::discord::queue_persistence_context(
        &shared,
        &ProviderKind::Claude,
        key.channel_id,
    );
    let item = Intervention {
        author_id: serenity::model::id::UserId::new(7),
        author_is_bot: false,
        message_id: serenity::model::id::MessageId::new(8149999),
        queued_generation: 1,
        source_message_ids: vec![],
        source_message_queued_generations: vec![],
        source_text_segments: vec![],
        text: "next".into(),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: vec![],
    };
    assert!(
        shared
            .mailbox(key.channel_id)
            .enqueue(item, persistence.clone())
            .await
            .enqueued
    );
    let queue = runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("claude")
        .join(&persistence.token_hash)
        .join(format!("{}.json", f.ticket.channel_id));
    let bytes = std::fs::read(&queue).unwrap();
    std::fs::remove_file(&queue).unwrap();
    std::fs::create_dir(&queue).unwrap();
    let row = inflight::inflight_state_path(
        &inflight::inflight_runtime_root().unwrap(),
        &ProviderKind::Claude,
        f.ticket.channel_id,
    );
    let before = std::fs::read(&row).unwrap();
    let mut events =
        crate::services::discord::turn_completion_events::subscribe_turn_completion_events(&shared);
    assert!(
        !b2b_submit(&shared, cleanup.clone(), &f.history)
            .await
            .unwrap()
    );
    assert!(
        shared
            .mailbox(key.channel_id)
            .snapshot()
            .await
            .cancel_token
            .is_none()
    );
    assert!(actor.is_completion_cleanup());
    assert_eq!(
        shared
            .restart
            .global_active
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert_eq!(std::fs::read(&row).unwrap(), before);
    assert!(events.try_recv().is_err());
    assert!(
        !f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .cleanup_complete
    );
    std::fs::remove_dir(&queue).unwrap();
    std::fs::write(&queue, bytes).unwrap();
    assert!(b2b_submit(&shared, cleanup, &f.history).await.unwrap());
    assert!(!row.exists());
    assert!(events.try_recv().unwrap().queue_is_eligible());
}

#[tokio::test]
async fn native_8148_s2_transfer_closes_debt_without_successor_row_or_wake() {
    use crate::services::discord::inflight;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    for (n, (successor_lease, missing_row, reuse_actor)) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
        (true, false, true),
    ]
    .into_iter()
    .enumerate()
    {
        let f = Fixture::at(
            runtime.path().join(format!("runtime/transfer-{n}.json")),
            8148991 + n as u64,
            true,
        );
        let shared = b2b_shared(None);
        let (key, actor, cleanup) = s2_primary(&f, &shared).await;
        assert!(
            cleanup.drive(&f.history, &shared).await.is_err(),
            "result must already be durable"
        );
        let released = shared
            .mailbox(key.channel_id)
            .finish_turn(crate::services::discord::queue_persistence_context(
                &shared,
                &ProviderKind::Claude,
                key.channel_id,
            ))
            .await;
        assert!(released.removed_token.is_some());
        let successor = if reuse_actor {
            actor.clone()
        } else {
            Arc::new(CancelToken::new())
        };
        if successor_lease {
            shared
                .mailbox(key.channel_id)
                .restore_active_turn(
                    successor.clone(),
                    serenity::model::id::UserId::new(7),
                    serenity::model::id::MessageId::new(key.user_msg_id + 1),
                )
                .await;
        }
        let path = inflight::inflight_state_path(
            &inflight::inflight_runtime_root().unwrap(),
            &ProviderKind::Claude,
            f.ticket.channel_id,
        );
        let mut foreign = serde_json::to_value(
            inflight::load_inflight_state(&ProviderKind::Claude, f.ticket.channel_id).unwrap(),
        )
        .unwrap();
        std::fs::write(&path, b"{unreadable").unwrap();
        assert!(
            b2b_submit(&shared, cleanup.clone(), &f.history)
                .await
                .is_err()
        );
        assert!(
            !f.history
                .native_settlement("native-fixture", &f.ticket)
                .unwrap()
                .cleanup_complete
        );

        foreign["turn_nonce"] = "successor".into();
        let bytes = serde_json::to_vec(&foreign).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        if missing_row {
            std::fs::remove_file(&path).unwrap();
        }
        let mut events =
            crate::services::discord::turn_completion_events::subscribe_turn_completion_events(
                &shared,
            );
        let active = shared
            .restart
            .global_active
            .load(std::sync::atomic::Ordering::SeqCst);
        for _ in 0..2 {
            assert!(
                b2b_submit(&shared, cleanup.clone(), &f.history)
                    .await
                    .unwrap()
            );
        }
        if missing_row {
            assert!(!path.exists());
        } else {
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        }
        assert!(events.try_recv().is_err());
        assert_eq!(
            shared
                .restart
                .global_active
                .load(std::sync::atomic::Ordering::SeqCst),
            active
        );
        assert!(!actor.is_completion_cleanup());
        let snapshot = shared.mailbox(key.channel_id).snapshot().await;
        if successor_lease {
            assert!(Arc::ptr_eq(
                snapshot.cancel_token.as_ref().unwrap(),
                &successor
            ));
        } else {
            assert!(snapshot.cancel_token.is_none());
        }
        assert!(
            f.history
                .native_settlement("native-fixture", &f.ticket)
                .unwrap()
                .cleanup_complete
        );
        assert!(
            crate::services::tui_input::human_frame::history::v2::native::boot_records(
                &f.ticket
                    .source
                    .as_ref()
                    .unwrap()
                    .transcript
                    .with_extension("json"),
                "claude"
            )
            .unwrap()
            .is_empty()
        );
    }
}

#[tokio::test]
async fn native_8148_s2_panic_payload_is_contained_and_native_actor_still_replies() {
    for owned in [false, true] {
        let result: Result<(), String> =
            crate::services::discord::turn_finalizer::actor_state::contain_panic(async move {
                if owned {
                    std::panic::panic_any(String::from("native-owned-payload"));
                } else {
                    panic!("native-borrowed-payload");
                }
            })
            .await;
        assert_eq!(
            result.unwrap_err(),
            if owned {
                "native-owned-payload"
            } else {
                "native-borrowed-payload"
            }
        );
    }
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::at(runtime.path().join("runtime/panic.json"), 8148980, true);
    let shared = b2b_shared(None);
    let (_, _, cleanup) = s2_primary(&f, &shared).await;
    assert!(b2b_submit(&shared, cleanup, &f.history).await.unwrap());
}

#[tokio::test]
async fn native_8148_s2_withdrawal_preseed_same_and_different_ticket_pg() {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::services::message_outbox::{
        OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe,
    };
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = b2b_shared(Some(pool.clone()));
    for (n, same) in [true, false].into_iter().enumerate() {
        let f = Fixture::at(
            runtime.path().join(format!("runtime/preseed-{n}.json")),
            8148981 + n as u64,
            false,
        );
        let cleanup = s2_withdraw(&f, &shared).await;
        let mut ticket = f.ticket.clone();
        if !same {
            ticket.extra.insert("other-ticket".into(), true.into());
        }
        let stable = serde_json::to_vec(&("native-fixture", &ticket)).unwrap();
        let dedupe = format!("native-withdrawal:{}", blake3::hash(&stable));
        let target = format!("channel:{}", f.ticket.channel_id);
        enqueue_outbox_pg_returning_id_with_persistent_dedupe(
            &pool,
            OutboxMessage {
                target: &target,
                content: "입력이 실행 전에 철회되었습니다.",
                bot: "claude",
                source: "retained_input_notice",
                reason_code: None,
                session_key: Some(&dedupe),
            },
        )
        .await
        .unwrap();
        assert!(b2b_submit(&shared, cleanup, &f.history).await.unwrap());
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox WHERE target=$1 AND source='retained_input_notice'").bind(&target).fetch_one(&pool).await.unwrap();
        assert_eq!(count, if same { 1 } else { 2 });
        assert!(
            f.history
                .native_settlement("native-fixture", &f.ticket)
                .unwrap()
                .withdrawal_notice
        );
    }
    drop(shared);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_s2_blocked_pg_does_not_hold_finalizer_actor() {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(1).await;
    let shared = b2b_shared(Some(pool.clone()));
    let f = Fixture::at(runtime.path().join("runtime/blocked.json"), 8148983, false);
    let cleanup = s2_withdraw(&f, &shared).await;
    let held = pool.acquire().await.unwrap();
    // Drive the submit to its first await before inspecting it. A concurrent history
    // read would contend with the submit's nonblocking settlement read.
    tokio::time::pause();
    let mut submit = Box::pin(b2b_submit(&shared, cleanup, &f.history));
    let first_poll = futures::poll!(submit.as_mut());
    assert!(first_poll.is_pending(), "PG submit returned {first_poll:?}");
    let key = TurnKey::new(ChannelId::new(8148984), 8148985, 1);
    shared
        .turn_finalizer
        .register_start(key, ProviderKind::Claude, RelayOwnerKind::None, &shared);
    let actor = CancelToken::new();
    assert!(
        !adk_test_support::test_support::wait::await_within(
            shared.turn_finalizer.native_scope(key, &actor),
            std::time::Duration::from_millis(500)
        )
        .await
        .unwrap()
    );
    let after_start = futures::poll!(submit.as_mut());
    assert!(
        after_start.is_pending(),
        "Start must be answered while PG submit is pending, got {after_start:?}"
    );
    let error = adk_test_support::test_support::wait::await_within(
        submit,
        std::time::Duration::from_secs(5),
    )
    .await
    .unwrap_err();
    tokio::time::resume();
    assert_eq!(error, "native withdrawal outbox timed out");
    let pending = f
        .history
        .native_settlement("native-fixture", &f.ticket)
        .unwrap();
    assert!(pending.outcome.is_some());
    assert!(!pending.withdrawal_notice && !pending.cleanup_complete);
    drop(held);
    drop(shared);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_8148_p2_transfer_ledger_settlement_is_a_neutral_bridge_exit() {
    use crate::services::discord::turn_finalizer::native_prepare::Handle;
    use crate::services::discord::{inflight, turn_bridge::native_input};
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::at(runtime.path().join("runtime/frames.json"), 81489951, true);
    let shared = b2b_shared(None);
    let (key, actor) = b2b_active(&f, &shared).await;
    let row = b2b_row(&f);
    shared.turn_finalizer.register_start(
        key,
        ProviderKind::Claude,
        crate::services::discord::inflight::RelayOwnerKind::None,
        &shared,
    );
    let handle = Handle::prepare(
        &shared,
        key,
        Some(actor.clone()),
        f.history.clone(),
        "native-fixture".into(),
        f.ticket.clone(),
    )
    .await
    .unwrap();
    let prepared = NativePrepared::capture(
        &f.history,
        "native-fixture",
        f.ticket.clone(),
        key,
        Some(actor.clone()),
        &shared,
    )
    .await
    .unwrap();
    prepared.any_key(&f.history).unwrap();
    let batch = b2b_batch(&f);
    let cleanup = prepared
        .admit(
            &batch,
            &batch,
            0,
            &f.ticket.source.as_ref().unwrap().target,
            &f.history,
            &shared,
        )
        .await
        .unwrap();
    let successor = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        "next-episode".into(),
    )));
    shared
        .mailbox(key.channel_id)
        .restore_active_turn(
            successor.clone(),
            serenity::model::id::UserId::new(7),
            serenity::model::id::MessageId::new(key.user_msg_id + 7),
        )
        .await;
    shared
        .restart
        .global_active
        .store(77, std::sync::atomic::Ordering::SeqCst);
    let mut next = row.clone();
    next.user_msg_id = key.user_msg_id + 7;
    next.turn_nonce = Some("next-episode".into());
    next.hosted_execution_nonce = Some("next-runtime".into());
    let path = inflight::inflight_state_path(
        &inflight::inflight_runtime_root().unwrap(),
        &ProviderKind::Claude,
        row.channel_id,
    );
    let bytes = serde_json::to_vec(&next).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let mut events =
        crate::services::discord::turn_completion_events::subscribe_turn_completion_events(&shared);
    assert!(b2b_submit(&shared, cleanup, &f.history).await.unwrap());
    assert!(!actor.is_completion_cleanup());
    assert_eq!(
        native_input::state(&shared, &ProviderKind::Claude, &row, &actor).await,
        native_input::State::Settled
    );
    assert_eq!(
        native_input::state(&shared, &ProviderKind::Claude, &row, &successor).await,
        native_input::State::Legacy
    );
    for mut body in [
        "external-after-close-1".to_string(),
        "external-after-close-2".into(),
        "external-after-close-3".into(),
    ] {
        assert!(
            native_input::reject_legacy_body(
                &shared,
                &ProviderKind::Claude,
                &row,
                &actor,
                &mut body
            )
            .await
        );
        assert!(body.is_empty());
    }
    assert!(native_input::neutral_exit(&shared, &ProviderKind::Claude, &row, &actor).await);
    assert!(Arc::ptr_eq(
        shared
            .mailbox(key.channel_id)
            .snapshot()
            .await
            .cancel_token
            .as_ref()
            .unwrap(),
        &successor
    ));
    assert_eq!(std::fs::read(path).unwrap(), bytes);
    assert_eq!(
        shared
            .restart
            .global_active
            .load(std::sync::atomic::Ordering::SeqCst),
        77
    );
    assert!(events.try_recv().is_err());
    drop(handle);
}

async fn control_next_head(
    mailbox: crate::services::turn_orchestrator::ChannelMailboxHandle,
    channel: u64,
    root: &std::path::Path,
) {
    use crate::services::discord::queue_io::input_owner::drive::{self, Drive, Front};
    use crate::services::turn_orchestrator::PendingQueueItem;
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    mailbox
        .v2_adopt(
            root.join("runtime").join(format!("next-{channel}.json")),
            format!("next-{channel}"),
        )
        .await
        .unwrap();
    let original: PendingQueueItem = serde_json::from_value(json!({"author_id":7,"message_id":channel+2,
        "channel_id":channel,"source_message_ids":[channel+2],"queued_generation":1,"text":"다음 원본"})).unwrap();
    mailbox
        .v2_admit_ticket(original, format!("admission-{channel}"))
        .await
        .unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let hand_count = count.clone();
    let hand_mailbox = mailbox.clone();
    let (done, completion) = tokio::sync::oneshot::channel();
    let done = Arc::new(std::sync::Mutex::new(Some(done)));
    let drive = Arc::new(Drive {
        notice: None,
        mailbox,
        channel,
        handoff: Arc::new(move |front: Front| {
            let mailbox = hand_mailbox.clone();
            let count = hand_count.clone();
            Box::pin(async move {
                let _claim = drive::claim_turn(&mailbox, front.1.message_id, &front)
                    .await?
                    .ok_or("claim missing")?;
                mailbox.v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("owner missing")?;
                let attempt = serde_json::from_value(json!({"nonce":format!("next-{channel}"),"provider":"claude",
                    "target":{"host":"herdr","owner":"next-pane","root":"/test","execution_nonce":"next-epoch"},
                    "source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}}))
                    .map_err(|error| error.to_string())?;
                let key = owner.reserve_unit(attempt, |item| Some(("user".into(), item.text.clone())))?;
                drop(owner.arm(&key, 1)?);
                owner.settle(&key, true, 2)
            }).await?;
                count.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }),
        settled: Some(Arc::new(move || {
            let done = done.clone();
            Box::pin(async move {
                if let Some(done) = done.lock().unwrap().take() {
                    let _ = done.send(());
                }
            })
        })),
    });
    drive::wake(drive.clone());
    drive::wake(drive);
    await_within(completion, WAIT_CAP).await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

async fn control_case(kind: &str) {
    use crate::services::discord::turn_finalizer::native_prepare::Handle;
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    let runtime = crate::config::TestRuntimeRootGuard::new();
    if kind == "cancel" {
        let registry = crate::services::turn_orchestrator::ChannelMailboxRegistry::default();
        let outside = registry.handle(ChannelId::new(81489790));
        let error = await_within(
            outside.v2_adopt(runtime.path().join("outside-runtime.json"), "probe".into()),
            WAIT_CAP,
        )
        .await
        .unwrap_err();
        assert!(error.contains("directory sync unconfirmed"), "{error}");
        let inside = registry.handle(ChannelId::new(81489791));
        await_within(
            inside.v2_adopt(
                runtime.path().join("runtime/inside-runtime.json"),
                "probe".into(),
            ),
            WAIT_CAP,
        )
        .await
        .unwrap();
    }
    let channel = 81489701
        + ["cancel", "terminate", "clear", "stop"]
            .iter()
            .position(|v| *v == kind)
            .unwrap() as u64;
    let f = Fixture::at(
        runtime.path().join(format!("runtime/{kind}.json")),
        channel,
        true,
    );
    let shared = b2b_shared(None);
    let (key, actor) = b2b_active(&f, &shared).await;
    b2b_row(&f);
    shared.turn_finalizer.register_start(
        key,
        ProviderKind::Claude,
        crate::services::discord::inflight::RelayOwnerKind::None,
        &shared,
    );
    if kind == "clear" {
        shared
            .mailbox(key.channel_id)
            .v2_adopt(
                runtime.path().join(format!("runtime/next-{channel}.json")),
                format!("next-{channel}"),
            )
            .await
            .unwrap();
        let input = serde_json::from_value(serde_json::json!({"author_id":7,"message_id":channel+9,"channel_id":channel,"source_message_ids":[channel+9],"queued_generation":1,"text":"V2 clear pending"})).unwrap();
        shared
            .mailbox(key.channel_id)
            .v2_admit_ticket(input, "clear-pending".into())
            .await
            .unwrap();
        assert!(
            shared
                .mailbox(key.channel_id)
                .snapshot()
                .await
                .v2_queue
                .is_some()
        );
    }
    let custody = await_within(
        Handle::prepare(
            &shared,
            key,
            Some(actor.clone()),
            f.history.clone(),
            "native-fixture".into(),
            f.ticket.clone(),
        ),
        WAIT_CAP,
    )
    .await
    .unwrap();
    if kind == "clear" {
        let row_path = crate::services::discord::inflight::inflight_state_path(
            &crate::services::discord::inflight::inflight_runtime_root().unwrap(),
            &ProviderKind::Claude,
            channel,
        );
        let row_before = std::fs::read(&row_path).unwrap();
        let before =
            std::fs::read(runtime.path().join(format!("runtime/next-{channel}.json"))).unwrap();
        let rejected = crate::services::discord::mailbox_clear_channel(
            &shared,
            &ProviderKind::Claude,
            key.channel_id,
        )
        .await;
        assert!(rejected.removed_token.is_none());
        assert_eq!(std::fs::read(row_path).unwrap(), row_before);
        assert!(rejected.persistence.failed.contains(&"native_input"));
        assert_eq!(
            std::fs::read(runtime.path().join(format!("runtime/next-{channel}.json"))).unwrap(),
            before
        );
        assert!(
            f.history
                .native_settlement("native-fixture", &f.ticket)
                .unwrap()
                .outcome
                .is_none()
        );
        assert_eq!(
            shared
                .restart
                .global_active
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }
    f.history
        .note_native_any_key("native-fixture", &f.ticket)
        .unwrap();
    let mut events =
        crate::services::discord::turn_completion_events::subscribe_turn_completion_events(&shared);
    match kind {
        "cancel" | "terminate" => {
            let event = if kind == "cancel" {
                crate::services::discord::turn_finalizer::TerminalEvent::Cancel
            } else {
                crate::services::discord::turn_finalizer::TerminalEvent::HostTerminated
            };
            let result = await_within(
                shared.turn_finalizer.submit_terminal(
                    key,
                    ProviderKind::Claude,
                    event,
                    crate::services::discord::turn_finalizer::FinalizeContext::host_terminated(),
                    shared.clone(),
                ),
                WAIT_CAP,
            )
            .await;
            assert!(matches!(
                result,
                crate::services::discord::turn_finalizer::FinalizeOutcome::Finalized { .. }
            ));
        }
        "clear" => {
            let result = await_within(
                crate::services::discord::mailbox_clear_channel(
                    &shared,
                    &ProviderKind::Claude,
                    key.channel_id,
                ),
                WAIT_CAP,
            )
            .await;
            assert!(result.removed_token.is_some());
            assert!(result.persistence.failed.is_empty());
        }
        "stop" => {
            let result = await_within(
                crate::services::discord::mailbox_finish::mailbox_finish_stopped_turn(
                    &shared,
                    &ProviderKind::Claude,
                    key.channel_id,
                    Some(&actor),
                    crate::services::discord::mailbox_finish::MailboxLookup::Peek,
                ),
                WAIT_CAP,
            )
            .await;
            assert!(matches!(
                result,
                crate::services::turn_orchestrator::TokenFinish::Finished(_)
            ));
        }
        _ => unreachable!(),
    }
    let settlement = f
        .history
        .native_settlement("native-fixture", &f.ticket)
        .unwrap();
    assert_eq!(
        settlement.outcome.as_ref().map(|o| &o.disposition),
        Some(&Disposition::Cancelled),
        "{kind}: control outcome must precede release"
    );
    await_within(
        async {
            while !f
                .history
                .native_settlement("native-fixture", &f.ticket)
                .unwrap()
                .cleanup_complete
            {
                tokio::task::yield_now().await;
            }
        },
        WAIT_CAP,
    )
    .await;
    assert!(
        shared
            .mailbox(key.channel_id)
            .snapshot()
            .await
            .cancel_token
            .is_none()
    );
    assert!(
        crate::services::discord::inflight::load_inflight_state_read_only(
            &ProviderKind::Claude,
            channel
        )
        .is_none()
    );
    assert_eq!(
        shared
            .restart
            .global_active
            .load(std::sync::atomic::Ordering::SeqCst),
        if matches!(kind, "clear" | "stop") {
            1
        } else {
            0
        }
    );
    let before = f
        .history
        .native_settlement("native-fixture", &f.ticket)
        .unwrap();
    let stale = await_within(
        shared.mailbox(key.channel_id).finish_turn_if_token(
            Some(actor),
            crate::services::discord::queue_persistence_context(
                &shared,
                &ProviderKind::Claude,
                key.channel_id,
            ),
        ),
        WAIT_CAP,
    )
    .await;
    assert!(!matches!(
        stale,
        crate::services::turn_orchestrator::TokenFinish::Finished(_)
    ));
    assert_eq!(
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap(),
        before
    );
    await_within(async {
        loop {
            let event = events.recv().await.unwrap();
            if event.phase == crate::services::discord::turn_completion_events::TurnCompletionPhase::QueueEligible { break; }
        }
    }, WAIT_CAP).await;
    control_next_head(shared.mailbox(key.channel_id), channel, runtime.path()).await;
    drop(custody);
}

#[tokio::test]
async fn native_8148_control_cancel_lease_row_and_head_progress() {
    control_case("cancel").await;
}
#[tokio::test]
async fn native_8148_control_terminate_lease_row_and_head_progress() {
    control_case("terminate").await;
}
#[tokio::test]
async fn native_8148_control_clear_lease_row_and_head_progress() {
    control_case("clear").await;
}
#[tokio::test]
async fn native_8148_control_stop_lease_row_and_head_progress() {
    control_case("stop").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_8148_control_failed_admission_and_successor_preserve_all_axes() {
    use crate::services::discord::turn_finalizer::native_prepare::Handle;
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::at(runtime.path().join("runtime/refusal.json"), 81489720, true);
    let shared = b2b_shared(None);
    let (key, actor) = b2b_active(&f, &shared).await;
    let row = b2b_row(&f);
    shared.turn_finalizer.register_start(
        key,
        ProviderKind::Claude,
        crate::services::discord::inflight::RelayOwnerKind::None,
        &shared,
    );
    let custody = await_within(
        Handle::prepare(
            &shared,
            key,
            Some(actor.clone()),
            f.history.clone(),
            "native-fixture".into(),
            f.ticket.clone(),
        ),
        WAIT_CAP,
    )
    .await
    .unwrap();
    let bytes = std::fs::read(runtime.path().join("runtime/refusal.json")).unwrap();
    for keyed in [false, true] {
        if keyed {
            f.history
                .note_native_any_key("native-fixture", &f.ticket)
                .unwrap();
        }
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(
                runtime
                    .path()
                    .join("runtime/refusal.json")
                    .with_extension("lock"),
            )
            .unwrap();
        if keyed {
            lock.lock().unwrap();
        }
        let result = await_within(
            shared.mailbox(key.channel_id).finish_turn_if_token(
                Some(actor.clone()),
                crate::services::discord::queue_persistence_context(
                    &shared,
                    &ProviderKind::Claude,
                    key.channel_id,
                ),
            ),
            WAIT_CAP,
        )
        .await;
        assert!(matches!(
            result,
            crate::services::turn_orchestrator::TokenFinish::Unavailable
        ));
        drop(lock);
        assert!(
            f.history
                .native_settlement("native-fixture", &f.ticket)
                .unwrap()
                .outcome
                .is_none()
        );
        assert!(Arc::ptr_eq(
            shared
                .mailbox(key.channel_id)
                .snapshot()
                .await
                .cancel_token
                .as_ref()
                .unwrap(),
            &actor
        ));
        assert_eq!(
            shared
                .restart
                .global_active
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }
    let successor = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        "successor".into(),
    )));
    await_within(
        shared.mailbox(key.channel_id).restore_active_turn(
            successor.clone(),
            serenity::model::id::UserId::new(8),
            serenity::model::id::MessageId::new(key.user_msg_id + 10),
        ),
        WAIT_CAP,
    )
    .await;
    let result = await_within(
        crate::services::discord::mailbox_clear_channel(
            &shared,
            &ProviderKind::Claude,
            key.channel_id,
        ),
        WAIT_CAP,
    )
    .await;
    assert!(result.removed_token.is_none());
    assert!(result.persistence.failed.contains(&"native_input"));
    assert!(Arc::ptr_eq(
        shared
            .mailbox(key.channel_id)
            .snapshot()
            .await
            .cancel_token
            .as_ref()
            .unwrap(),
        &successor
    ));
    let after = crate::services::discord::inflight::load_inflight_state_read_only(
        &ProviderKind::Claude,
        row.channel_id,
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(after).unwrap(),
        serde_json::to_value(row).unwrap()
    );
    assert!(
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .outcome
            .is_none()
    );
    assert!(!bytes.is_empty());
    drop(custody);
}

#[tokio::test]
async fn native_8148_control_native_result_and_control_outcome_have_one_winner() {
    use crate::services::discord::turn_finalizer::native_prepare::Handle;
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    let runtime = crate::config::TestRuntimeRootGuard::new();
    for native_first in [true, false] {
        let f = Fixture::at(
            runtime
                .path()
                .join(format!("runtime/race-{native_first}.json")),
            81489730 + u64::from(native_first),
            true,
        );
        let shared = b2b_shared(None);
        let (key, actor) = b2b_active(&f, &shared).await;
        b2b_row(&f);
        shared.turn_finalizer.register_start(
            key,
            ProviderKind::Claude,
            crate::services::discord::inflight::RelayOwnerKind::None,
            &shared,
        );
        let custody = await_within(
            Handle::prepare(
                &shared,
                key,
                Some(actor.clone()),
                f.history.clone(),
                "native-fixture".into(),
                f.ticket.clone(),
            ),
            WAIT_CAP,
        )
        .await
        .unwrap();
        let prepared = NativePrepared::capture(
            &f.history,
            "native-fixture",
            f.ticket.clone(),
            key,
            Some(actor),
            &shared,
        )
        .await
        .unwrap();
        prepared.any_key(&f.history).unwrap();
        let batch = b2b_batch(&f);
        let work = prepared
            .admit(
                &batch,
                &batch,
                0,
                &f.ticket.source.as_ref().unwrap().target,
                &f.history,
                &shared,
            )
            .await
            .unwrap();
        if native_first {
            assert!(b2b_submit(&shared, work, &f.history).await.unwrap());
        } else {
            await_within(
                shared.turn_finalizer.submit_terminal(
                    key,
                    ProviderKind::Claude,
                    crate::services::discord::turn_finalizer::TerminalEvent::Cancel,
                    crate::services::discord::turn_finalizer::FinalizeContext::host_terminated(),
                    shared.clone(),
                ),
                WAIT_CAP,
            )
            .await;
            assert!(b2b_submit(&shared, work, &f.history).await.is_err());
        }
        if native_first {
            await_within(
                shared.turn_finalizer.submit_terminal(
                    key,
                    ProviderKind::Claude,
                    crate::services::discord::turn_finalizer::TerminalEvent::Cancel,
                    crate::services::discord::turn_finalizer::FinalizeContext::host_terminated(),
                    shared.clone(),
                ),
                WAIT_CAP,
            )
            .await;
        }
        await_within(
            async {
                while !f
                    .history
                    .native_settlement("native-fixture", &f.ticket)
                    .unwrap()
                    .cleanup_complete
                {
                    tokio::task::yield_now().await;
                }
            },
            WAIT_CAP,
        )
        .await;
        let result = f
            .history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap();
        assert_eq!(
            result.outcome.unwrap().disposition,
            if native_first {
                Disposition::Executed
            } else {
                Disposition::Cancelled
            }
        );
        assert_eq!(
            shared
                .restart
                .global_active
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        assert!(
            shared
                .mailbox(key.channel_id)
                .snapshot()
                .await
                .cancel_token
                .is_none()
        );
        control_next_head(
            shared.mailbox(key.channel_id),
            f.ticket.channel_id,
            runtime.path(),
        )
        .await;
        drop(custody);
    }
}

fn review_soft_input(id: u64) -> crate::services::turn_orchestrator::Intervention {
    crate::services::turn_orchestrator::pending_queue_item_to_intervention(
        serde_json::from_value(serde_json::json!({"author_id":7,"message_id":id,
            "source_message_ids":[id],"queued_generation":1,"text":"retained V1 input"}))
        .unwrap(),
        std::time::SystemTime::now(),
        std::time::Instant::now(),
    )
}

#[tokio::test]
async fn native_8148_review_v1_partial_release_keeps_terminal_accounting() {
    use crate::services::discord::{inflight, turn_completion_events};
    use crate::services::turn_orchestrator::test_support::{fail_queue_saves, queue_save_faults};
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use std::sync::atomic::Ordering;
    let _root = crate::config::TestRuntimeRootGuard::new();
    for capture_only in [false, true] {
        let channel = ChannelId::new(81489850 + u64::from(capture_only));
        let shared = b2b_shared(None);
        let provider = ProviderKind::Antigravity;
        let finish_context = crate::services::discord::turn_finalizer::FinalizeContext {
            clear_inflight: true,
            ..crate::services::discord::turn_finalizer::FinalizeContext::bridge()
        };
        let actor = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
            "v1-exact".into(),
        )));
        shared
            .mailbox(channel)
            .restore_active_turn(
                actor.clone(),
                serenity::model::id::UserId::new(7),
                serenity::model::id::MessageId::new(channel.get() + 1),
            )
            .await;
        shared.restart.global_active.store(1, Ordering::SeqCst);
        let key = TurnKey::new(channel, channel.get() + 1, 1).with_episode_nonce(Some("v1-exact"));
        let mut row = inflight::InflightTurnState::new(
            provider.clone(),
            channel.get(),
            None,
            7,
            key.user_msg_id,
            key.user_msg_id,
            "pipe input".into(),
            None,
            None,
            None,
            None,
            0,
        );
        row.turn_nonce = Some("v1-exact".into());
        row.born_generation = 1;
        inflight::save_inflight_state(&row).unwrap();
        let context =
            crate::services::discord::queue_persistence_context(&shared, &provider, channel);
        assert!(
            shared
                .mailbox(channel)
                .enqueue(review_soft_input(channel.get() + 2), context)
                .await
                .enqueued
        );
        assert!(shared.mailbox(channel).snapshot().await.v2_queue.is_none());
        let mut events = turn_completion_events::subscribe_turn_completion_events(&shared);
        fail_queue_saves(channel, 1);
        if capture_only {
            let captured = await_within(
                crate::services::discord::turn_finalizer::episode::claim_normal_episode(
                    &shared,
                    &provider,
                    key,
                    true,
                    Some(actor.clone()),
                ),
                WAIT_CAP,
            )
            .await
            .unwrap()
            .unwrap();
            assert!(
                captured
                    .finish
                    .removed_token
                    .as_ref()
                    .is_some_and(|t| Arc::ptr_eq(t, &actor))
            );
            assert!(captured.finish.persistence_error.is_some());
            let snapshot = captured.snapshot;
            let finish = captured.finish;
            let result =
                crate::services::discord::turn_finalizer::finalize::do_finalize_with_release(
                    key,
                    provider,
                    &crate::services::discord::turn_finalizer::TerminalEvent::Complete,
                    finish_context,
                    snapshot.as_ref(),
                    &shared,
                    Some(finish),
                    false,
                )
                .await;
            assert!(matches!(
                result,
                crate::services::discord::turn_finalizer::FinalizeOutcome::Finalized {
                    removed_token: Some(_),
                    ..
                }
            ));
        } else {
            let mut ledger = HashMap::from([(
                key.exact_key(),
                LedgerEntry::registered(
                    key,
                    provider.clone(),
                    crate::services::discord::inflight::RelayOwnerKind::None,
                    None,
                    crate::services::discord::turn_finalizer::completion_admission::CompletionAdmissionPlan::Immediate,
                    None,
                ),
            )]);
            let mut pending = HashMap::new();
            let evidence = || crate::services::discord::turn_finalizer::episode::TerminalEvidence {
                episode_captured: true,
                turn_nonce: Some("v1-exact".into()),
                claim_snapshot: None,
                probed_tmux_session: None,
            };
            let result = await_within(
                crate::services::discord::turn_finalizer::terminal_handler::handle_terminal(
                    &mut ledger,
                    &mut pending,
                    key,
                    provider.clone(),
                    crate::services::discord::turn_finalizer::TerminalEvent::Complete,
                    finish_context,
                    evidence(),
                    &shared,
                ),
                WAIT_CAP,
            )
            .await;
            assert!(matches!(
                result,
                crate::services::discord::turn_finalizer::FinalizeOutcome::Finalized {
                    removed_token: Some(_),
                    ..
                }
            ));
            assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
            let mut released = 0;
            let mut eligible = 0;
            while let Ok(event) = events.try_recv() {
                released += usize::from(
                    event.phase == turn_completion_events::TurnCompletionPhase::MailboxReleased,
                );
                eligible += usize::from(event.queue_is_eligible());
            }
            assert_eq!((released, eligible), (1, 1));
            let duplicate =
                crate::services::discord::turn_finalizer::terminal_handler::handle_terminal(
                    &mut ledger,
                    &mut pending,
                    key,
                    provider,
                    crate::services::discord::turn_finalizer::TerminalEvent::Complete,
                    finish_context,
                    evidence(),
                    &shared,
                )
                .await;
            assert!(matches!(
                duplicate,
                crate::services::discord::turn_finalizer::FinalizeOutcome::AlreadyFinalized
            ));
            crate::services::discord::turn_finalizer::reconcile::reconcile(
                &mut ledger,
                &mut pending,
                &shared,
            )
            .await;
            assert!(events.try_recv().is_err());
        }
        assert_eq!(queue_save_faults(channel, true), 0);
        assert!(actor.cancelled.load(Ordering::SeqCst));
        assert!(actor.is_completion_cleanup());
        assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
        let snapshot = shared.mailbox(channel).snapshot().await;
        assert!(snapshot.cancel_token.is_none());
        assert_eq!(snapshot.intervention_queue.len(), 1);
        assert!(
            inflight::load_inflight_state_read_only(&row.provider_kind().unwrap(), channel.get())
                .is_none()
        );
    }
}

#[tokio::test]
async fn native_8148_review_control_partial_release_debits_before_retry() {
    use crate::services::turn_orchestrator::test_support::{fail_queue_saves, queue_save_faults};
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::at(
        runtime.path().join("runtime/control-partial.json"),
        81489852,
        true,
    );
    let shared = b2b_shared(None);
    let (key, actor) = b2b_active(&f, &shared).await;
    let row = b2b_row(&f);
    let prepared = NativePrepared::capture(
        &f.history,
        "native-fixture",
        f.ticket.clone(),
        key,
        Some(actor.clone()),
        &shared,
    )
    .await
    .unwrap();
    prepared.install_control(&f.history, &shared).await.unwrap();
    prepared.any_key(&f.history).unwrap();
    let context = crate::services::discord::queue_persistence_context(
        &shared,
        &ProviderKind::Claude,
        key.channel_id,
    );
    assert!(
        shared
            .mailbox(key.channel_id)
            .enqueue(review_soft_input(81489854), context)
            .await
            .enqueued
    );
    f.history
        .try_native_control(
            "native-fixture",
            &f.ticket,
            Disposition::Cancelled,
            Some(serde_json::to_value(row).unwrap()),
        )
        .unwrap();
    let mut entry = LedgerEntry::registered(
        key,
        ProviderKind::Claude,
        crate::services::discord::inflight::RelayOwnerKind::None,
        None,
        crate::services::discord::turn_finalizer::completion_admission::CompletionAdmissionPlan::Immediate,
        None,
    );
    entry.completion_admission.native_input = Some(false);
    entry.native_inputs.insert("partial".into(), prepared);
    let mut events =
        crate::services::discord::turn_completion_events::subscribe_turn_completion_events(&shared);
    fail_queue_saves(key.channel_id, 1);
    crate::services::discord::turn_finalizer::terminal_handler::native_policy::reconcile(
        &mut entry, &shared,
    )
    .await;
    assert_eq!(queue_save_faults(key.channel_id, true), 0);
    assert!(
        shared
            .mailbox(key.channel_id)
            .snapshot()
            .await
            .cancel_token
            .is_none()
    );
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
    assert!(
        !f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .cleanup_complete
    );
    assert!(events.try_recv().is_err());
    crate::services::discord::turn_finalizer::terminal_handler::native_policy::reconcile(
        &mut entry, &shared,
    )
    .await;
    assert!(
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .cleanup_complete
    );
    assert!(events.try_recv().unwrap().queue_is_eligible());
    crate::services::discord::turn_finalizer::terminal_handler::native_policy::reconcile(
        &mut entry, &shared,
    )
    .await;
    assert!(events.try_recv().is_err());
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
    assert!(!actor.is_completion_cleanup());
}

#[tokio::test(flavor = "current_thread")]
async fn native_8148_partial_retry_crosses_registration_and_actor_reconcile() {
    use crate::services::discord::turn_finalizer::native_prepare::Handle;
    use crate::services::turn_orchestrator::test_support::{fail_queue_saves, queue_save_faults};
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::at(
        runtime.path().join("runtime/actor-partial.json"),
        81489855,
        true,
    );
    let shared = b2b_shared(None);
    let (key, actor) = b2b_active(&f, &shared).await;
    let row = b2b_row(&f);
    let finalizer = shared.turn_finalizer.clone();
    finalizer.register_start(
        key,
        ProviderKind::Claude,
        crate::services::discord::inflight::RelayOwnerKind::None,
        &shared,
    );
    let handle = await_within(
        Handle::prepare(
            &shared,
            key,
            Some(actor.clone()),
            f.history.clone(),
            "native-fixture".into(),
            f.ticket.clone(),
        ),
        WAIT_CAP,
    )
    .await
    .unwrap();
    f.history
        .note_native_any_key("native-fixture", &f.ticket)
        .unwrap();
    let context = crate::services::discord::queue_persistence_context(
        &shared,
        &ProviderKind::Claude,
        key.channel_id,
    );
    assert!(
        shared
            .mailbox(key.channel_id)
            .enqueue(review_soft_input(81489857), context)
            .await
            .enqueued
    );
    let mut events =
        crate::services::discord::turn_completion_events::subscribe_turn_completion_events(&shared);
    fail_queue_saves(key.channel_id, 1);
    f.history
        .try_native_control(
            "native-fixture",
            &f.ticket,
            Disposition::Cancelled,
            Some(serde_json::to_value(&row).unwrap()),
        )
        .unwrap();
    await_within(
        async {
            while shared.restart.global_active.load(Ordering::SeqCst) != 0 {
                tokio::task::yield_now().await;
            }
        },
        WAIT_CAP,
    )
    .await;
    assert_eq!(queue_save_faults(key.channel_id, true), 0);
    assert!(
        !f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .cleanup_complete
    );
    assert!(events.try_recv().is_err());
    assert!(
        shared
            .mailbox(key.channel_id)
            .snapshot()
            .await
            .cancel_token
            .is_none()
    );
    let event = await_within(events.recv(), WAIT_CAP).await.unwrap();
    assert!(event.queue_is_eligible());
    let settled = f
        .history
        .native_settlement("native-fixture", &f.ticket)
        .unwrap();
    assert!(settled.cleanup_complete);
    assert_eq!(
        settled.outcome.as_ref().unwrap().disposition,
        Disposition::Cancelled
    );
    assert!(
        await_within(finalizer.native_settled(key, &actor), WAIT_CAP)
            .await
            .unwrap()
    );
    f.history
        .try_native_control(
            "native-fixture",
            &f.ticket,
            Disposition::Cancelled,
            Some(serde_json::to_value(&row).unwrap()),
        )
        .unwrap();
    assert!(
        await_within(finalizer.native_settled(key, &actor), WAIT_CAP)
            .await
            .unwrap()
    );
    assert!(events.try_recv().is_err());
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
    assert!(!actor.is_completion_cleanup());
    drop(handle);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_8148_merge_real_custody_refuses_clear_before_and_after_v2_adoption() {
    use crate::services::discord::turn_finalizer::native_prepare::Handle;
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use futures::FutureExt;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    for (adopted_first, read_only) in [(false, false), (true, false), (true, true)] {
        let channel = 8_148_991 + u64::from(adopted_first) + u64::from(read_only);
        let history_path = runtime.path().join(format!("runtime/merge-{channel}.json"));
        let f = Fixture::at(history_path.clone(), channel, true);
        let shared = b2b_shared(None);
        let (key, actor) = b2b_active(&f, &shared).await;
        let row = b2b_row(&f);
        shared.turn_finalizer.register_start(
            key,
            ProviderKind::Claude,
            crate::services::discord::inflight::RelayOwnerKind::None,
            &shared,
        );
        let custody = await_within(
            Handle::prepare(
                &shared,
                key,
                Some(actor.clone()),
                f.history.clone(),
                "native-fixture".into(),
                f.ticket.clone(),
            ),
            WAIT_CAP,
        )
        .await
        .unwrap();
        f.history
            .note_native_any_key("native-fixture", &f.ticket)
            .unwrap();
        let persistence = crate::services::discord::queue_persistence_context(
            &shared,
            &ProviderKind::Claude,
            key.channel_id,
        );
        let (path, namespace) =
            crate::services::turn_orchestrator::v2_queue(&persistence, key.channel_id).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let snapshot = serde_json::json!({"version":2,"namespace":namespace,
            "items":[{"author_id":7,"message_id":channel+10,"channel_id":channel,
                "source_message_ids":[channel+10],"queued_generation":1,"text":"next"}],
            "head_injection":null,"retained_inputs":[],"terminal_identities":[]});
        std::fs::write(&path, serde_json::to_vec(&snapshot).unwrap()).unwrap();
        if adopted_first {
            shared
                .mailbox(key.channel_id)
                .v2_adopt(path.clone(), namespace)
                .await
                .unwrap();
        }
        if read_only {
            std::fs::write(&path, br#"{"version":3,"items":[]}"#).unwrap();
        }
        let before = std::fs::read(&path).unwrap();
        let history_before = std::fs::read(&history_path).unwrap();
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(history_path.with_extension("lock"))
            .unwrap();
        if !read_only {
            lock.lock().unwrap();
        }
        let signal = crate::services::turn_orchestrator::ChannelMailboxRegistry::default()
            .turn_finished(key.channel_id);
        let refused = await_within(
            crate::services::discord::mailbox_clear_channel(
                &shared,
                &ProviderKind::Claude,
                key.channel_id,
            ),
            WAIT_CAP,
        )
        .await;
        assert_eq!(
            refused.persistence.failed,
            [if read_only {
                "queue_read_only"
            } else {
                "native_input"
            }]
        );
        assert!(refused.removed_token.is_none());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(std::fs::read(&history_path).unwrap(), history_before);
        assert!(signal.wait().now_or_never().is_none());
        assert!(Arc::ptr_eq(
            shared
                .mailbox(key.channel_id)
                .snapshot()
                .await
                .cancel_token
                .as_ref()
                .unwrap(),
            &actor
        ));
        assert_eq!(
            shared
                .restart
                .global_active
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert_eq!(
            serde_json::to_value(
                crate::services::discord::inflight::load_inflight_state_read_only(
                    &ProviderKind::Claude,
                    channel,
                )
                .unwrap()
            )
            .unwrap(),
            serde_json::to_value(row).unwrap()
        );
        eprintln!(
            "MERGE_CLEAR_CASE adopted={adopted_first} read_only={read_only} all_axes_preserved"
        );
        drop(lock);
        drop(custody);
    }
}

#[tokio::test]
async fn native_8148_supply_backstop_keeps_keyed_input_after_watcher_start_pg() {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::services::discord::turn_finalizer::{actor_state, native_prepare};
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for watcher_deadline in [false, true] {
        let f = Fixture::at(
            runtime
                .path()
                .join(format!("runtime/backstop-{watcher_deadline}.json")),
            81489860 + u64::from(watcher_deadline),
            true,
        );
        let shared = b2b_shared(Some(pool.clone()));
        let (key, actor) = b2b_active(&f, &shared).await;
        let row = b2b_row(&f);
        let mut ledger = HashMap::new();
        let mut pending = HashMap::new();
        let mut cached = None;
        let start = |owner| {
            crate::services::discord::turn_finalizer::actor_state::FinalizeMsg::Start {
            key,
            provider: ProviderKind::Claude,
            relay_owner: owner,
            recovery_lease: None,
            completion_admission_plan:
                crate::services::discord::turn_finalizer::completion_admission::CompletionAdmissionPlan::Immediate,
            shared: Arc::downgrade(&shared),
        }
        };
        actor_state::handle_start(
            start(crate::services::discord::inflight::RelayOwnerKind::None),
            &mut ledger,
            &mut pending,
            &mut cached,
        );
        let (ack, rx) = oneshot::channel();
        native_prepare::handle(
            crate::services::discord::turn_finalizer::actor_state::FinalizeMsg::NativeRegister {
                key,
                actor: Some(actor.clone()),
                history: f.history.clone(),
                namespace: "native-fixture".into(),
                ticket: Box::new(f.ticket.clone()),
                shared: shared.clone(),
                ack,
            },
            &mut ledger,
        )
        .await;
        let input = rx.await.unwrap().unwrap();
        let (ack, rx) = oneshot::channel();
        native_prepare::handle(
            crate::services::discord::turn_finalizer::actor_state::FinalizeMsg::NativeKeyed {
                key,
                input,
                keyed: true,
                history: f.history.clone(),
                shared: shared.clone(),
                ack,
            },
            &mut ledger,
        )
        .await;
        rx.await.unwrap().unwrap();
        actor_state::handle_start(
            start(crate::services::discord::inflight::RelayOwnerKind::Watcher),
            &mut ledger,
            &mut pending,
            &mut cached,
        );
        let entry = ledger.get_mut(&key.exact_key()).unwrap();
        assert!(entry.watcher_backstop_deadline.is_some());
        let due = Instant::now() - Duration::from_secs(1);
        if watcher_deadline {
            entry.watcher_backstop_deadline = Some(due);
        } else {
            entry.terminal_deadline = Some(due);
        }
        assert!(
            crate::services::discord::turn_finalizer::watcher_backstop::watcher_backstop_turn_is_terminal(
                &shared,
                key,
                &ProviderKind::Claude,
                true
            )
        );
        let mut events =
            crate::services::discord::turn_completion_events::subscribe_turn_completion_events(
                &shared,
            );
        crate::services::discord::turn_finalizer::reconcile::reconcile(
            &mut ledger,
            &mut pending,
            &shared,
        )
        .await;
        let settlement = f
            .history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap();
        assert!(
            settlement.outcome.is_none(),
            "generic backstop created a native result"
        );
        assert!(!settlement.cleanup_complete);
        assert_eq!(
            ledger[&key.exact_key()].phase,
            crate::services::discord::turn_finalizer::actor_state::Phase::Pending
        );
        let current = shared.mailbox(key.channel_id).snapshot().await;
        assert!(Arc::ptr_eq(current.cancel_token.as_ref().unwrap(), &actor));
        assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 1);
        assert_eq!(
            serde_json::to_value(
                crate::services::discord::inflight::load_inflight_state_read_only(
                    &ProviderKind::Claude,
                    key.channel_id.get()
                )
                .unwrap()
            )
            .unwrap(),
            serde_json::to_value(row).unwrap()
        );
        assert!(events.try_recv().is_err());
    }
    pool.close().await;
    db.drop().await;
}

struct SupplyBindings {
    events: std::sync::Mutex<Vec<crate::services::tui_o::writer::binding::BindingEvent>>,
    notice: tokio::sync::watch::Sender<u64>,
}
impl crate::services::tui_o::writer::binding::BindingEvents for SupplyBindings {
    fn binding_events_since(
        &self,
        channel: u64,
        after: u64,
    ) -> Result<Vec<crate::services::tui_o::writer::binding::BindingEvent>, String> {
        Ok(self
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.channel_id == channel && e.seq > after)
            .cloned()
            .collect())
    }
    fn subscribe(&self, _: u64) -> tokio::sync::watch::Receiver<u64> {
        self.notice.subscribe()
    }
}

type SupplyWriter = crate::services::tui_o::writer::deliver::ChannelWriter<
    crate::services::tui_o::writer::host::test_io::Posts,
    crate::services::tui_o::writer::host::test_io::AnyLease,
    crate::services::tui_o::writer::host::test_io::Alarms,
>;
struct SupplyCapture {
    writer: SupplyWriter,
    sources: crate::services::tui_o::writer::rotation::Sources<SupplyBindings>,
    deriver: crate::services::tui_o::writer::pieces::UnitDeriver,
    owed: std::collections::VecDeque<crate::services::tui_o::writer::pieces::Derived>,
    bindings: Arc<SupplyBindings>,
    _store: crate::services::tui_o::store::OStore,
}
impl SupplyCapture {
    fn new(f: &Fixture, root: &std::path::Path, enabled: bool) -> Self {
        use sha2::Digest;
        Self::resume_at(f, root, enabled, 0, hex::encode(sha2::Sha256::digest(b"")))
    }
    fn resume_at(
        f: &Fixture,
        root: &std::path::Path,
        enabled: bool,
        through: u64,
        prefix_hash: String,
    ) -> Self {
        let dev = f.ticket.source.as_ref().unwrap().file[0];
        Self::resume_at_dev(f, root, enabled, (through, prefix_hash), dev)
    }
    /// Binds the fixture transcript under `dev`, as a writer that stored it before a renumber.
    fn resume_at_dev(
        f: &Fixture,
        root: &std::path::Path,
        enabled: bool,
        (through, prefix_hash): (u64, String),
        dev: u64,
    ) -> Self {
        use crate::services::tui_o::{
            store::{InitSource, Initialized, OStore, StoreConfig},
            writer::{
                binding::{
                    BindingCause, BindingEvent, BindingEvidence, BindingRecord, BindingTarget,
                },
                host::test_io::{Alarms, AnyLease, Posts},
            },
        };
        let s = f.ticket.source.as_ref().unwrap();
        let source = SourceId {
            session_id: s.session_id.clone(),
            path: s.transcript.clone(),
            dev,
            ino: s.file[1],
        };
        let channel = f.ticket.channel_id;
        let event = BindingEvent {
            seq: 1,
            channel_id: channel,
            provider: ShadowProvider::Claude,
            tmux_session: "fixture-pane".into(),
            execution_nonce: "incarnation-1".into(),
            committed_at: chrono::Utc::now(),
            record: BindingRecord::Bound {
                old: None,
                new: BindingTarget::Source(source.clone()),
                cause: BindingCause::Startup,
                parent_hint: None,
                evidence: BindingEvidence {
                    hook_event: "SessionStart".into(),
                    received_at: chrono::Utc::now(),
                    reclaims: false,
                },
            },
        };
        let bindings = Arc::new(SupplyBindings {
            events: std::sync::Mutex::new(vec![event]),
            notice: tokio::sync::watch::channel(1).0,
        });
        std::fs::create_dir_all(root).unwrap();
        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root)
            .unwrap()
            .unwrap();
        let era = store
            .begin_fixture_era(&[channel], chrono::Utc::now(), |channel| {
                Ok(Initialized {
                    channel,
                    sources: vec![InitSource {
                        source_id: source.clone(),
                        delivery_start: through,
                        prefix_hash: prefix_hash.clone(),
                    }],
                    initial_anchor: 100,
                    build_digest: "native-supply".into(),
                    at: chrono::Utc::now(),
                    policy_parent: None,
                })
            })
            .unwrap();
        let gate = Arc::new(crate::services::tui_o::ownership::OwnershipGate::default());
        gate.acquired();
        let writer = SupplyWriter::new(
            store.open_channel(&era, channel).unwrap().unwrap(),
            gate,
            Arc::new(Posts::default()),
            AnyLease,
            Alarms::default(),
        );
        let mut rig = Self {
            writer,
            sources: crate::services::tui_o::writer::rotation::Sources::new(
                channel,
                ShadowProvider::Claude,
                bindings.clone(),
            )
            .with_native_inputs(enabled),
            deriver: crate::services::tui_o::writer::pieces::UnitDeriver::new(
                channel,
                ShadowProvider::Claude,
            ),
            owed: Default::default(),
            bindings,
            _store: store,
        };
        rig.sources
            .resume(&mut rig.writer, &mut rig.deriver, &mut rig.owed)
            .unwrap();
        rig.sources.follow(&mut rig.writer).unwrap();
        rig.sources
            .capture(&mut rig.writer, &mut rig.deriver, &mut rig.owed)
            .unwrap();
        rig
    }
    async fn poll(&mut self, shared: &Arc<SharedData>) {
        self.sources.follow(&mut self.writer).unwrap();
        self.sources
            .capture(&mut self.writer, &mut self.deriver, &mut self.owed)
            .unwrap();
        self.sources.tend(&mut self.writer).unwrap();
        let port = crate::services::discord::turn_finalizer::terminal_handler::native_supply::port(
            self.writer.channel(),
            shared.clone(),
            self.bindings.clone(),
        );
        self.sources.offer_native(&port).await;
    }
}

async fn supply_register(
    f: &Fixture,
    shared: &Arc<SharedData>,
    key: TurnKey,
    actor: Option<Arc<CancelToken>>,
) {
    shared.turn_finalizer.register_start(
        key,
        ProviderKind::Claude,
        crate::services::discord::inflight::RelayOwnerKind::None,
        shared,
    );
    let (ack, rx) = oneshot::channel();
    shared
        .turn_finalizer
        .tx
        .send(
            crate::services::discord::turn_finalizer::actor_state::FinalizeMsg::NativeRegister {
                key,
                actor,
                history: f.history.clone(),
                namespace: "native-fixture".into(),
                ticket: Box::new(f.ticket.clone()),
                shared: shared.clone(),
                ack,
            },
        )
        .unwrap();
    let input = adk_test_support::test_support::wait::await_within(
        rx,
        adk_test_support::test_support::wait::WAIT_CAP,
    )
    .await
    .unwrap()
    .unwrap();
    let (ack, rx) = oneshot::channel();
    shared
        .turn_finalizer
        .tx
        .send(
            crate::services::discord::turn_finalizer::actor_state::FinalizeMsg::NativeKeyed {
                key,
                input,
                keyed: true,
                history: f.history.clone(),
                shared: shared.clone(),
                ack,
            },
        )
        .unwrap();
    adk_test_support::test_support::wait::await_within(
        rx,
        adk_test_support::test_support::wait::WAIT_CAP,
    )
    .await
    .unwrap()
    .unwrap();
}

fn supply_rows(f: &Fixture, withdraw: bool, strict: bool) -> u64 {
    let text = "한국어 원본 입력";
    let mut rows =
        vec![serde_json::json!({"type":"queue-operation","operation":"enqueue","content":text})];
    if withdraw {
        rows.push(
            serde_json::json!({"type":"queue-operation","operation":"remove","content":text}),
        );
    } else {
        rows.extend([serde_json::json!({"type":"queue-operation","operation":"dequeue"}),serde_json::json!({"type":"user","uuid":"own","sessionId":"native","message":{"content":text}})]);
        rows.push(if strict {
            serde_json::json!({"type":"system","subtype":"turn_duration"})
        } else {
            serde_json::json!({"type":"Stop"})
        });
    }
    let own_end = rows.iter().map(|v| format!("{v}\n").len() as u64).sum();
    for i in 0..3 {
        rows.push(serde_json::json!({"type":"user","uuid":format!("external-{i}"),"sessionId":"native","origin":"human","promptSource":"typed","turnOrigin":"human","message":{"content":format!("external input {i}")}}));
        rows.push(serde_json::json!({"type":"system","subtype":"turn_duration"}));
    }
    std::fs::write(
        &f.ticket.source.as_ref().unwrap().transcript,
        rows.iter().map(|v| format!("{v}\n")).collect::<String>(),
    )
    .unwrap();
    own_end
}

#[tokio::test]
async fn native_8148_supply_same_o_capture_late_receipt_closes_once_before_foreign_typed_runs_pg() {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::services::tui_o::shadow::capture::io_trace;
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let f = Fixture::at(
        runtime.path().join("runtime/supply-live.json"),
        81489870,
        true,
    );
    let own_end = supply_rows(&f, false, true);
    let shared = b2b_shared(Some(pool.clone()));
    let (key, actor) = b2b_active(&f, &shared).await;
    let own_row = b2b_row(&f);
    use sha2::Digest;
    let bytes = std::fs::read(&f.ticket.source.as_ref().unwrap().transcript).unwrap();
    let prefix_hash = hex::encode(sha2::Sha256::digest(&bytes[..own_end as usize]));
    io_trace::take();
    println!("NATIVE_PREFIX_PHASE baseline begin");
    let baseline = SupplyCapture::resume_at(
        &f,
        &runtime.path().join("supply-baseline-store"),
        false,
        own_end,
        prefix_hash.clone(),
    );
    println!("NATIVE_PREFIX_PHASE baseline end");
    let baseline_io = io_trace::take();
    drop(baseline);
    println!("NATIVE_PREFIX_PHASE projection begin");
    let mut capture = SupplyCapture::resume_at(
        &f,
        &runtime.path().join("supply-store"),
        true,
        own_end,
        prefix_hash,
    );
    println!("NATIVE_PREFIX_PHASE projection end");
    let projection_io = io_trace::take();
    assert_eq!(baseline_io, projection_io);
    println!("NATIVE_PREFIX_IO baseline={baseline_io:?} projection={projection_io:?}");
    let port = crate::services::discord::turn_finalizer::terminal_handler::native_supply::port(
        f.ticket.channel_id,
        shared.clone(),
        capture.bindings.clone(),
    );
    io_trace::take();
    println!("NATIVE_PREFIX_PHASE facts begin");
    capture.sources.offer_native(&port).await;
    assert!(
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .outcome
            .is_none()
    );
    supply_register(&f, &shared, key, Some(actor.clone())).await;
    let s = f.ticket.source.as_ref().unwrap();
    assert_eq!(
        f.history.receipt(
            "native-fixture",
            &f.ticket.key,
            (&s.transcript, 0, "user", Some("own"), "한국어 원본 입력")
        ),
        Some(true)
    );
    let mut events =
        crate::services::discord::turn_completion_events::subscribe_turn_completion_events(&shared);
    capture.sources.offer_native(&port).await;
    let settlement = f
        .history
        .native_settlement("native-fixture", &f.ticket)
        .unwrap();
    assert_eq!(
        settlement.outcome.as_ref().unwrap().disposition,
        Disposition::Executed
    );
    assert_eq!(
        settlement.outcome.as_ref().unwrap().range.unwrap()[1],
        own_end
    );
    assert!(settlement.cleanup_complete);
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
    assert!(
        shared
            .mailbox(key.channel_id)
            .snapshot()
            .await
            .cancel_token
            .is_none()
    );
    assert!(
        crate::services::discord::inflight::load_inflight_state_read_only(
            &ProviderKind::Claude,
            key.channel_id.get()
        )
        .is_none()
    );
    assert!(events.try_recv().unwrap().queue_is_eligible());
    assert!(
        shared
            .turn_finalizer
            .native_settled(key, &actor)
            .await
            .unwrap()
    );
    let mut legacy_body = "external input 0\nexternal input 1\nexternal input 2".to_string();
    assert!(
        crate::services::discord::turn_bridge::native_input::reject_legacy_body(
            &shared,
            &ProviderKind::Claude,
            &own_row,
            &actor,
            &mut legacy_body
        )
        .await
    );
    assert!(legacy_body.is_empty());
    assert!(
        crate::services::discord::turn_bridge::native_input::neutral_exit(
            &shared,
            &ProviderKind::Claude,
            &own_row,
            &actor
        )
        .await
    );
    let before = std::fs::read(runtime.path().join("runtime/supply-live.json")).unwrap();
    capture.sources.offer_native(&port).await;
    assert!(events.try_recv().is_err());
    assert_eq!(
        std::fs::read(runtime.path().join("runtime/supply-live.json")).unwrap(),
        before
    );
    assert!(io_trace::take().is_empty());
    println!("NATIVE_PREFIX_PHASE facts end");
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_supply_withdraw_reaches_native_actor_row_and_next_head_pg() {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let f = Fixture::at(
        runtime.path().join("runtime/supply-withdraw.json"),
        81489872,
        true,
    );
    supply_rows(&f, true, true);
    let shared = b2b_shared(Some(pool.clone()));
    let (key, actor) = b2b_active(&f, &shared).await;
    b2b_row(&f);
    supply_register(&f, &shared, key, Some(actor)).await;
    let mut capture = SupplyCapture::new(&f, &runtime.path().join("withdraw-store"), true);
    capture.poll(&shared).await;
    let result = f
        .history
        .native_settlement("native-fixture", &f.ticket)
        .unwrap();
    assert_eq!(
        result.outcome.unwrap().disposition,
        Disposition::WithdrawnNotExecuted
    );
    assert!(result.withdrawal_notice && result.cleanup_complete);
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
    control_next_head(
        shared.mailbox(key.channel_id),
        key.channel_id.get(),
        runtime.path(),
    )
    .await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_supply_stop_labels_do_not_close_the_prepared_input_pg() {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let f = Fixture::at(
        runtime.path().join("runtime/supply-stop-only.json"),
        81489874,
        true,
    );
    let own_end = supply_rows(&f, false, false);
    let path = &f.ticket.source.as_ref().unwrap().transcript;
    let mut bytes = std::fs::read(path).unwrap();
    bytes.truncate(own_end as usize);
    bytes.extend_from_slice(b"{\"type\":\"Stop\"}\n{\"type\":\"Stop\"}\n");
    std::fs::write(path, bytes).unwrap();
    let shared = b2b_shared(Some(pool.clone()));
    let (key, actor) = b2b_active(&f, &shared).await;
    let row = b2b_row(&f);
    supply_register(&f, &shared, key, Some(actor.clone())).await;
    let s = f.ticket.source.as_ref().unwrap();
    assert_eq!(
        f.history.receipt(
            "native-fixture",
            &f.ticket.key,
            (&s.transcript, 0, "user", Some("own"), "한국어 원본 입력")
        ),
        Some(true)
    );
    let mut capture = SupplyCapture::new(&f, &runtime.path().join("stop-only-store"), true);
    capture.poll(&shared).await;
    assert!(
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .outcome
            .is_none()
    );
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 1);
    assert!(Arc::ptr_eq(
        shared
            .mailbox(key.channel_id)
            .snapshot()
            .await
            .cancel_token
            .as_ref()
            .unwrap(),
        &actor
    ));
    let mut body = "three Stop labels".into();
    assert!(
        crate::services::discord::turn_bridge::native_input::reject_legacy_body(
            &shared,
            &ProviderKind::Claude,
            &row,
            &actor,
            &mut body
        )
        .await
    );
    assert!(body.is_empty());
    pool.close().await;
    db.drop().await;
}

struct PausedSupply {
    inner: Arc<dyn crate::services::tui_o::writer::actor::native_input::EvidencePort>,
    entered: std::sync::Mutex<Option<oneshot::Sender<()>>>,
    resume: std::sync::Mutex<Option<oneshot::Receiver<()>>>,
}
impl crate::services::tui_o::writer::actor::native_input::EvidencePort for PausedSupply {
    fn snapshot(
        &self,
        origin: crate::services::tui_o::writer::input_notices::NoticeOrigin,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<
                        crate::services::tui_o::writer::actor::native_input::Snapshot,
                        String,
                    >,
                > + Send
                + '_,
        >,
    > {
        self.inner.snapshot(origin)
    }
    fn retry(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        self.inner.retry()
    }
    fn offer(
        &self,
        observed: Observation,
        current: Observation,
        index: usize,
        origin: crate::services::tui_o::writer::input_notices::NoticeOrigin,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, String>> + Send + '_>>
    {
        Box::pin(async move {
            let resume = self.resume.lock().unwrap().take();
            if let Some(resume) = resume {
                self.entered
                    .lock()
                    .unwrap()
                    .take()
                    .unwrap()
                    .send(())
                    .unwrap();
                adk_test_support::test_support::wait::await_within(
                    resume,
                    adk_test_support::test_support::wait::WAIT_CAP,
                )
                .await
                .map_err(|e| e.to_string())?;
            }
            self.inner.offer(observed, current, index, origin).await
        })
    }
}

#[tokio::test]
async fn native_8148_supply_late_offer_preserves_control_results_and_successors_pg() {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for (i, kind) in ["cancel", "terminate", "clear", "stop", "operator"]
        .into_iter()
        .enumerate()
    {
        let f = Fixture::at(
            runtime
                .path()
                .join(format!("runtime/supply-race-{kind}.json")),
            81489880 + i as u64,
            true,
        );
        supply_rows(&f, false, true);
        let shared = b2b_shared(Some(pool.clone()));
        let (key, actor) = b2b_active(&f, &shared).await;
        let row = b2b_row(&f);
        supply_register(&f, &shared, key, Some(actor.clone())).await;
        let s = f.ticket.source.as_ref().unwrap();
        assert_eq!(
            f.history.receipt(
                "native-fixture",
                &f.ticket.key,
                (&s.transcript, 0, "user", Some("own"), "한국어 원본 입력")
            ),
            Some(true)
        );
        if kind == "clear" {
            shared
                .mailbox(key.channel_id)
                .v2_adopt(
                    runtime.path().join(format!("runtime/race-v2-{i}.json")),
                    format!("supply-race-{i}"),
                )
                .await
                .unwrap();
        }
        let mut capture =
            SupplyCapture::new(&f, &runtime.path().join(format!("race-store-{i}")), true);
        let port = crate::services::discord::turn_finalizer::terminal_handler::native_supply::port(
            f.ticket.channel_id,
            shared.clone(),
            capture.bindings.clone(),
        );
        let (entered, rx) = oneshot::channel();
        let (resume, waiting) = oneshot::channel();
        let port = crate::services::tui_o::writer::actor::native_input::NativePort {
            inner: Arc::new(PausedSupply {
                inner: port.inner,
                entered: std::sync::Mutex::new(Some(entered)),
                resume: std::sync::Mutex::new(Some(waiting)),
            }),
        };
        let offer = tokio::spawn(async move {
            capture.sources.offer_native(&port).await;
        });
        await_within(rx, WAIT_CAP).await.unwrap();
        match kind {
            "cancel" | "terminate" => {
                await_within(
                    shared.turn_finalizer.submit_terminal(
                        key,
                        ProviderKind::Claude,
                        if kind == "cancel" {
                            crate::services::discord::turn_finalizer::TerminalEvent::Cancel
                        } else {
                            crate::services::discord::turn_finalizer::TerminalEvent::HostTerminated
                        },
                        crate::services::discord::turn_finalizer::FinalizeContext::host_terminated(
                        ),
                        shared.clone(),
                    ),
                    WAIT_CAP,
                )
                .await;
            }
            "clear" => {
                assert!(
                    await_within(
                        crate::services::discord::mailbox_clear_channel(
                            &shared,
                            &ProviderKind::Claude,
                            key.channel_id
                        ),
                        WAIT_CAP
                    )
                    .await
                    .removed_token
                    .is_some()
                );
            }
            "stop" => {
                assert!(matches!(
                    await_within(
                        crate::services::discord::mailbox_finish::mailbox_finish_stopped_turn(
                            &shared,
                            &ProviderKind::Claude,
                            key.channel_id,
                            Some(&actor),
                            crate::services::discord::mailbox_finish::MailboxLookup::Peek
                        ),
                        WAIT_CAP
                    )
                    .await,
                    crate::services::turn_orchestrator::TokenFinish::Finished(_)
                ));
            }
            "operator" => {
                let registry = crate::services::discord::health::HealthRegistry::new();
                shared.settings.write().await.allowed_channel_ids = vec![key.channel_id.get()];
                registry.register("claude".into(), shared.clone()).await;
                let expected = crate::services::discord::turn_lease::inspect(
                    &registry,
                    &ProviderKind::Claude,
                    key.channel_id,
                )
                .await
                .unwrap()
                .unwrap();
                let result = await_within(
                    crate::services::discord::turn_lease::release(
                        &registry,
                        crate::services::discord::turn_lease::ReleaseRequest {
                            expected,
                            reason: "isolated supply race fixture".into(),
                        },
                    ),
                    WAIT_CAP,
                )
                .await
                .unwrap();
                assert_eq!(result["released"], true);
            }
            _ => unreachable!(),
        }
        await_within(
            async {
                while !f
                    .history
                    .native_settlement("native-fixture", &f.ticket)
                    .unwrap()
                    .cleanup_complete
                {
                    tokio::task::yield_now().await;
                }
            },
            WAIT_CAP,
        )
        .await;
        let saved = f
            .history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .outcome
            .unwrap();
        assert_eq!(
            saved.disposition,
            if kind == "operator" {
                Disposition::OperatorReleased
            } else {
                Disposition::Cancelled
            }
        );
        let successor = Arc::new(CancelToken::from_persisted_turn_nonce(Some(format!(
            "supply-successor-{i}"
        ))));
        shared
            .mailbox(key.channel_id)
            .restore_active_turn(
                successor.clone(),
                serenity::model::id::UserId::new(8),
                serenity::model::id::MessageId::new(key.user_msg_id + 100),
            )
            .await;
        let mut next = row;
        next.user_msg_id = key.user_msg_id + 100;
        next.finalizer_turn_id = next.user_msg_id;
        next.turn_nonce = successor.turn_nonce().map(str::to_owned);
        next.hosted_execution_nonce = Some("successor-runtime".into());
        crate::services::discord::inflight::save_inflight_state(&next).unwrap();
        shared.restart.global_active.store(1, Ordering::SeqCst);
        let path = crate::services::discord::inflight::inflight_state_path(
            &crate::services::discord::inflight::inflight_runtime_root().unwrap(),
            &ProviderKind::Claude,
            key.channel_id.get(),
        );
        let before = std::fs::read(&path).unwrap();
        let mut events =
            crate::services::discord::turn_completion_events::subscribe_turn_completion_events(
                &shared,
            );
        resume.send(()).unwrap();
        adk_test_support::test_support::wait::await_within(offer, WAIT_CAP)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), before, "{kind}");
        assert_eq!(
            shared.restart.global_active.load(Ordering::SeqCst),
            1,
            "{kind}"
        );
        assert!(Arc::ptr_eq(
            shared
                .mailbox(key.channel_id)
                .snapshot()
                .await
                .cancel_token
                .as_ref()
                .unwrap(),
            &successor
        ));
        assert!(events.try_recv().is_err(), "{kind}");
        assert_eq!(
            f.history
                .native_settlement("native-fixture", &f.ticket)
                .unwrap()
                .outcome,
            Some(saved)
        );
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_supply_old_boot_debt_uses_original_generation_and_saved_result_pg() {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use std::sync::atomic::Ordering;
    for (i, (saved, keyed)) in [(false, true), (true, true), (false, false)]
        .into_iter()
        .enumerate()
    {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let root = runtime.path().join("runtime");
        let f = Fixture::at(root.join("injected_frames.json"), 81489892 + i as u64, true);
        supply_rows(&f, false, true);
        if keyed {
            f.history
                .note_native_any_key("native-fixture", &f.ticket)
                .unwrap();
        }
        let source = f.ticket.source.as_ref().unwrap();
        if !saved {
            assert_eq!(
                f.history.receipt(
                    "native-fixture",
                    &f.ticket.key,
                    (
                        &source.transcript,
                        0,
                        "user",
                        Some("own"),
                        "한국어 원본 입력"
                    )
                ),
                Some(true)
            );
        }
        let row = b2b_row(&f);
        if saved {
            let observed = b2b_batch(&f);
            let proof = &observed.evidence[0];
            let outcome = crate::services::tui_input::human_frame::history::v2::native::Outcome {
                disposition: Disposition::Executed,
                range: Some([proof.range.0, proof.range.1]),
                extra: serde_json::Map::from_iter([(
                    "native_proof".into(),
                    serde_json::to_value(proof).unwrap(),
                )]),
            };
            f.history
                .record_native_outcome("native-fixture", &f.ticket, &outcome)
                .unwrap();
        }
        let original = f
            .history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .outcome;
        let mut shared = b2b_shared(Some(pool.clone()));
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = 2;
        let boot =
            crate::services::discord::turn_finalizer::native_prepare::BootInputs::prepare(&root, 2)
                .unwrap();
        boot.restore(&shared).await.unwrap();
        let mut capture = SupplyCapture::new(
            &f,
            &runtime.path().join(format!("boot-supply-{saved}")),
            true,
        );
        capture.poll(&shared).await;
        let stored = f
            .history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap();
        assert_eq!(stored.ticket.owning_episode.as_ref().unwrap().generation, 1);
        if !keyed {
            assert!(stored.outcome.is_none());
            assert!(!stored.cleanup_complete);
            assert!(
                crate::services::discord::inflight::load_inflight_state_read_only(
                    &ProviderKind::Claude,
                    row.channel_id
                )
                .is_some()
            );
            pool.close().await;
            db.drop().await;
            continue;
        }
        assert!(stored.cleanup_complete);
        assert_eq!(
            stored.outcome.as_ref().unwrap().disposition,
            Disposition::Executed
        );
        if saved {
            assert_eq!(stored.outcome, original);
        }
        assert!(
            shared
                .mailbox(ChannelId::new(f.ticket.channel_id))
                .snapshot()
                .await
                .cancel_token
                .is_none()
        );
        assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
        assert!(
            crate::services::discord::inflight::load_inflight_state_read_only(
                &ProviderKind::Claude,
                row.channel_id
            )
            .is_none()
        );
        let before = f.history.json().unwrap();
        capture.poll(&shared).await;
        assert_eq!(f.history.json().unwrap(), before);
        pool.close().await;
        db.drop().await;
    }
}

#[tokio::test]
async fn native_8148_supply_port_recreation_keeps_saved_result_and_exact_row_custody_pg() {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::services::discord::inflight;
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(1).await;
    let f = Fixture::at(
        runtime.path().join("runtime/recreated-supply.json"),
        81489896,
        true,
    );
    supply_rows(&f, true, true);
    let shared = b2b_shared(Some(pool.clone()));
    let (key, actor) = b2b_active(&f, &shared).await;
    b2b_row(&f);
    supply_register(&f, &shared, key, Some(actor)).await;
    let mut capture = SupplyCapture::new(&f, &runtime.path().join("recreated-store"), true);
    let path = inflight::inflight_state_path(
        &inflight::inflight_runtime_root().unwrap(),
        &ProviderKind::Claude,
        key.channel_id.get(),
    );
    let held = pool.acquire().await.unwrap();
    capture.poll(&shared).await;
    let saved = f
        .history
        .native_settlement("native-fixture", &f.ticket)
        .unwrap();
    assert!(saved.outcome.is_some());
    assert!(!saved.cleanup_complete);
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 1);
    assert!(path.exists());
    drop(held);
    capture.poll(&shared).await;
    let settled = f
        .history
        .native_settlement("native-fixture", &f.ticket)
        .unwrap();
    assert!(settled.cleanup_complete);
    assert_eq!(settled.outcome, saved.outcome);
    assert!(!path.exists());
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_supply_busy_followers_preserve_parent_for_both_results_pg() {
    supply_busy_followers(true).await;
}
#[tokio::test]
async fn native_8148_receipt_busy_followers_without_manual_event_pg() {
    supply_busy_followers(false).await;
}
async fn supply_busy_followers(seed_receipt: bool) {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for withdraw in [false, true] {
        let channel = 81489900 + u64::from(withdraw);
        let parent = Fixture::at(
            runtime
                .path()
                .join(format!("runtime/parent-{withdraw}.json")),
            channel,
            true,
        );
        let initial = Fixture::at(
            runtime
                .path()
                .join(format!("runtime/child-seed-{withdraw}.json")),
            channel,
            false,
        );
        let mut input = initial.input.clone();
        input["identity"]["primary"] = (channel + 20).into();
        input["identity"]["sources"][0]["message_id"] = (channel + 20).into();
        let mut ticket = initial.ticket;
        ticket.key["identity"] = input["identity"].clone();
        let history = crate::services::tui_input::human_frame::history::v2::Registry::at(
            runtime
                .path()
                .join(format!("runtime/child-{withdraw}.json")),
        );
        history.prepare("native-fixture", &input).unwrap();
        history.prepare_native("native-fixture", &ticket).unwrap();
        let f = Fixture {
            history,
            ticket,
            input,
        };
        supply_rows(&f, withdraw, true);
        let shared = b2b_shared(Some(pool.clone()));
        let (parent_key, parent_actor) = b2b_active(&parent, &shared).await;
        let row = b2b_row(&parent);
        let path = crate::services::discord::inflight::inflight_state_path(
            &crate::services::discord::inflight::inflight_runtime_root().unwrap(),
            &ProviderKind::Claude,
            channel,
        );
        let before = std::fs::read(&path).unwrap();
        let key = TurnKey::new(parent_key.channel_id, channel + 20, 1);
        supply_register(&f, &shared, key, None).await;
        let source = f.ticket.source.as_ref().unwrap();
        if !withdraw && seed_receipt {
            assert_eq!(
                f.history.receipt(
                    "native-fixture",
                    &f.ticket.key,
                    (
                        &source.transcript,
                        0,
                        "user",
                        Some("own"),
                        "한국어 원본 입력"
                    )
                ),
                Some(true)
            );
        }
        let mut capture = SupplyCapture::new(
            &f,
            &runtime.path().join(format!("busy-source-{withdraw}")),
            true,
        );
        let mut events =
            crate::services::discord::turn_completion_events::subscribe_turn_completion_events(
                &shared,
            );
        capture.poll(&shared).await;
        capture.poll(&shared).await;
        let result = f
            .history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap();
        assert!(result.cleanup_complete);
        assert!(result.ticket.owning_episode.is_none());
        assert_eq!(
            result.outcome.unwrap().disposition,
            if withdraw {
                Disposition::WithdrawnNotExecuted
            } else {
                Disposition::Executed
            }
        );
        let notices: i64 =
            sqlx::query_scalar("SELECT count(*) FROM message_outbox WHERE target=$1")
                .bind(format!("channel:{channel}"))
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(notices, i64::from(withdraw));
        let transcripts: i64 =
            sqlx::query_scalar("SELECT count(*) FROM session_transcripts WHERE channel_id = $1")
                .bind(channel.to_string())
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            transcripts, 0,
            "a follower cannot record against its parent"
        );
        let snapshot = shared.mailbox(parent_key.channel_id).snapshot().await;
        assert!(Arc::ptr_eq(
            snapshot.cancel_token.as_ref().unwrap(),
            &parent_actor
        ));
        assert_eq!(
            snapshot.active_user_message_id.unwrap().get(),
            row.user_msg_id
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 1);
        assert!(events.try_recv().is_err());
    }
    pool.close().await;
    db.drop().await;
}

async fn supply_resume_binding(execution: &str, boot: bool, resolved: bool) {
    supply_resume_binding_receipt(execution, boot, resolved, true).await;
}
async fn supply_resume_binding_receipt(
    execution: &str,
    boot: bool,
    resolved: bool,
    seed_receipt: bool,
) {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::services::tui_o::writer::binding::{BindingCause, BindingRecord};
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = runtime.path().join("runtime");
    let f = Fixture::at_execution(root.join("injected_frames.json"), 81489910, true, execution);
    supply_rows(&f, false, true);
    let source = f.ticket.source.as_ref().unwrap();
    if seed_receipt {
        assert_eq!(
            f.history.receipt(
                "native-fixture",
                &f.ticket.key,
                (
                    &source.transcript,
                    0,
                    "user",
                    Some("own"),
                    "한국어 원본 입력"
                )
            ),
            Some(true)
        );
    }
    let mut shared = b2b_shared(Some(pool.clone()));
    let mut row = b2b_row(&f);
    row.hosted_execution_nonce = Some(execution.into());
    crate::services::discord::inflight::save_inflight_state(&row).unwrap();
    if boot {
        f.history
            .note_native_any_key("native-fixture", &f.ticket)
            .unwrap();
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = 2;
        crate::services::discord::turn_finalizer::native_prepare::BootInputs::prepare(&root, 2)
            .unwrap()
            .restore(&shared)
            .await
            .unwrap();
    } else {
        let (key, actor) = b2b_active(&f, &shared).await;
        supply_register(&f, &shared, key, Some(actor)).await;
    }
    let mut capture = SupplyCapture::new(&f, &runtime.path().join("resume-store"), true);
    {
        let mut events = capture.bindings.events.lock().unwrap();
        let mut resumed = events[0].clone();
        resumed.seq = 2;
        resumed.execution_nonce = "incarnation-2".into();
        if let BindingRecord::Bound { cause, .. } = &mut resumed.record {
            *cause = BindingCause::Resume;
        }
        if resolved && let BindingRecord::Bound { new, .. } = &mut resumed.record {
            *new = crate::services::tui_o::writer::binding::BindingTarget::Pending {
                payload_session_id: source.session_id.clone(),
                payload_transcript_path: source.transcript.clone(),
            };
        }
        events.push(resumed);
        if resolved {
            let mut resolve = events[0].clone();
            resolve.seq = 3;
            resolve.execution_nonce = "incarnation-2".into();
            let source = match &events[0].record {
                BindingRecord::Bound {
                    new: crate::services::tui_o::writer::binding::BindingTarget::Source(source),
                    ..
                } => source.clone(),
                _ => panic!("source bound"),
            };
            resolve.record = BindingRecord::Resolved {
                resolves_seq: 2,
                source,
            };
            events.push(resolve);
        }
    }
    capture.poll(&shared).await;
    let settled = f
        .history
        .native_settlement("native-fixture", &f.ticket)
        .unwrap();
    assert_eq!(
        settled.outcome.as_ref().map(|o| &o.disposition),
        Some(&Disposition::Executed),
        "{execution} boot={boot}: complete source evidence must be accepted"
    );
    assert!(settled.cleanup_complete);
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
    assert!(
        crate::services::discord::inflight::load_inflight_state_read_only(
            &ProviderKind::Claude,
            f.ticket.channel_id
        )
        .is_none()
    );
    let bytes = f.history.json().unwrap();
    capture.poll(&shared).await;
    assert_eq!(f.history.json().unwrap(), bytes);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_resume_binding_live_n2_pg() {
    supply_resume_binding("incarnation-2", false, false).await;
}
#[tokio::test]
async fn native_8148_resume_binding_live_n1_pg() {
    supply_resume_binding("incarnation-1", false, false).await;
}
#[tokio::test]
async fn native_8148_resume_binding_boot_n2_pg() {
    supply_resume_binding("incarnation-2", true, false).await;
}
#[tokio::test]
async fn native_8148_resume_binding_boot_n1_pg() {
    supply_resume_binding("incarnation-1", true, false).await;
}

#[tokio::test]
async fn native_8148_resume_coexisting_boot_and_live_use_their_own_bindings_pg() {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::services::tui_input::human_frame::history::v2::native::{Episode, Ticket};
    use crate::services::tui_o::writer::binding::{BindingCause, BindingRecord};
    use std::io::Write;
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = runtime.path().join("runtime");
    let old = Fixture::at(root.join("injected_frames.json"), 81489915, true);
    supply_rows(&old, false, true);
    let source = old.ticket.source.as_ref().unwrap();
    assert_eq!(
        old.history.receipt(
            "native-fixture",
            &old.ticket.key,
            (
                &source.transcript,
                0,
                "user",
                Some("own"),
                "한국어 원본 입력"
            )
        ),
        Some(true)
    );
    old.history
        .note_native_any_key("native-fixture", &old.ticket)
        .unwrap();
    b2b_row(&old);
    let mut shared = b2b_shared(Some(pool.clone()));
    Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = 2;
    crate::services::discord::turn_finalizer::native_prepare::BootInputs::prepare(&root, 2)
        .unwrap()
        .restore(&shared)
        .await
        .unwrap();
    let offset = std::fs::metadata(&source.transcript).unwrap().len();
    let current_id = old.ticket.channel_id + 2;
    let mut key = old.ticket.key.clone();
    key["identity"]["primary"] = current_id.into();
    key["identity"]["sources"][0]["message_id"] = current_id.into();
    key["attempt"]["nonce"] = "resumed-current".into();
    key["attempt"]["target"]["execution_nonce"] = "incarnation-2".into();
    key["attempt"]["source"]["offset"] = offset.into();
    let input = serde_json::json!({"identity":key["identity"],"attempt":key["attempt"],"original":{"author_id":7},"payload":{"frame":"current input"}});
    old.history.prepare("native-fixture", &input).unwrap();
    let ticket = Ticket {
        key: key.clone(),
        channel_id: old.ticket.channel_id,
        source: Some(old.history.source("native-fixture", &key).unwrap()),
        extra: Default::default(),
        owning_episode: Some(Episode {
            user_message_id: current_id,
            turn_nonce: "current-episode".into(),
            generation: 2,
            extra: Default::default(),
        }),
    };
    old.history
        .prepare_native("native-fixture", &ticket)
        .unwrap();
    let current = Fixture {
        history: old.history.clone(),
        ticket,
        input,
    };
    let rows = [
        serde_json::json!({"type":"queue-operation","operation":"enqueue","content":"current input"}),
        serde_json::json!({"type":"queue-operation","operation":"dequeue"}),
        serde_json::json!({"type":"user","uuid":"new-own","sessionId":"native","message":{"content":"current input"}}),
        serde_json::json!({"type":"system","subtype":"turn_duration"}),
    ];
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&source.transcript)
        .unwrap();
    for row in rows {
        writeln!(file, "{row}").unwrap();
    }
    file.sync_all().unwrap();
    drop(file);
    assert_eq!(
        current.history.receipt(
            "native-fixture",
            &current.ticket.key,
            (
                &source.transcript,
                offset,
                "user",
                Some("new-own"),
                "current input"
            )
        ),
        Some(true)
    );
    let (key, actor) = b2b_active(&current, &shared).await;
    let mut row = b2b_row(&current);
    row.hosted_execution_nonce = Some("incarnation-2".into());
    crate::services::discord::inflight::save_inflight_state(&row).unwrap();
    supply_register(&current, &shared, key, Some(actor)).await;
    let mut capture = SupplyCapture::new(&old, &runtime.path().join("coexisting-store"), true);
    {
        let mut events = capture.bindings.events.lock().unwrap();
        let mut resumed = events[0].clone();
        resumed.seq = 2;
        resumed.execution_nonce = "incarnation-2".into();
        if let BindingRecord::Bound { cause, .. } = &mut resumed.record {
            *cause = BindingCause::Resume;
        }
        events.push(resumed);
    }
    let mut events =
        crate::services::discord::turn_completion_events::subscribe_turn_completion_events(&shared);
    capture.poll(&shared).await;
    capture.poll(&shared).await;
    for input in [&old, &current] {
        let result = input
            .history
            .native_settlement("native-fixture", &input.ticket)
            .unwrap();
        assert_eq!(result.outcome.unwrap().disposition, Disposition::Executed);
        assert!(result.cleanup_complete);
    }
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
    assert!(
        crate::services::discord::turn_finalizer::native_prepare::boot_ready(
            &shared,
            key.channel_id
        )
        .await
    );
    let mut wakes = 0;
    while let Ok(event) = events.try_recv() {
        wakes += usize::from(event.queue_is_eligible());
    }
    assert_eq!(wakes, 1);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_resume_binding_pending_resolved_pg() {
    supply_resume_binding("incarnation-2", false, true).await;
}

fn barrier_receipt(f: &Fixture) {
    let source = f.ticket.source.as_ref().unwrap();
    assert_eq!(
        f.history.receipt(
            "native-fixture",
            &f.ticket.key,
            (
                &source.transcript,
                0,
                "user",
                Some("own"),
                "한국어 원본 입력"
            )
        ),
        Some(true)
    );
}

#[tokio::test]
async fn native_8148_barrier_live_idle_after_neutral_bridge_releases_once_pg() {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let f = Fixture::at(
        runtime.path().join("runtime/abstain-live.json"),
        81480461,
        true,
    );
    supply_rows(&f, false, false);
    let source = f.ticket.source.as_ref().unwrap();
    let all = std::fs::read_to_string(&source.transcript).unwrap();
    let lines: Vec<_> = all.lines().collect();
    std::fs::write(
        &source.transcript,
        lines[..lines.len() - 1].join("\n") + "\n",
    )
    .unwrap();
    let shared = b2b_shared(Some(pool.clone()));
    let (key, actor) = b2b_active(&f, &shared).await;
    let row = b2b_row(&f);
    supply_register(&f, &shared, key, Some(actor.clone())).await;
    shared
        .turn_finalizer
        .register_start_with_completion_admission(
            key,
            ProviderKind::Claude,
            RelayOwnerKind::None,
            CompletionAdmissionPlan::AfterTerminalProjectionAndDispositionSettled,
            &shared,
        );
    assert!(
        crate::services::discord::turn_bridge::native_input::neutral_exit(
            &shared,
            &ProviderKind::Claude,
            &row,
            &actor
        )
        .await
    );
    barrier_receipt(&f);
    let mut events =
        crate::services::discord::turn_completion_events::subscribe_turn_completion_events(&shared);
    let mut capture = SupplyCapture::new(&f, &runtime.path().join("abstain-store"), true);
    capture.poll(&shared).await;
    let held = f
        .history
        .native_settlement("native-fixture", &f.ticket)
        .unwrap();
    assert!(held.outcome.is_none());
    assert!(held.barrier("native-fixture").unwrap().is_some());
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 1);
    assert!(Arc::ptr_eq(
        shared
            .mailbox(key.channel_id)
            .snapshot()
            .await
            .cancel_token
            .as_ref()
            .unwrap(),
        &actor
    ));
    assert!(events.try_recv().is_err());
    use std::io::Write;
    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&source.transcript)
            .unwrap(),
        "{}",
        lines.last().unwrap()
    )
    .unwrap();
    capture
        .sources
        .capture(&mut capture.writer, &mut capture.deriver, &mut capture.owed)
        .unwrap();
    capture.poll(&shared).await;
    assert!(
        shared
            .turn_finalizer
            .native_settled(key, &actor)
            .await
            .unwrap()
    );
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
    assert!(
        shared
            .mailbox(key.channel_id)
            .snapshot()
            .await
            .cancel_token
            .is_none()
    );
    assert!(
        crate::services::discord::inflight::load_inflight_state_read_only(
            &ProviderKind::Claude,
            key.channel_id.get()
        )
        .is_none()
    );
    assert!(
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .outcome
            .is_none()
    );
    capture.poll(&shared).await;
    let mut eligible = 0;
    while let Ok(event) = events.try_recv() {
        eligible += usize::from(event.queue_is_eligible());
    }
    assert_eq!(eligible, 1);
    control_next_head(
        shared.mailbox(key.channel_id),
        key.channel_id.get(),
        runtime.path(),
    )
    .await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_8148_barrier_released_token_retries_exact_row_without_finalize_pg() {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(1).await;
    let f = Fixture::at(
        runtime.path().join("runtime/abstain-retry.json"),
        81480462,
        true,
    );
    supply_rows(&f, false, false);
    let shared = b2b_shared(Some(pool.clone()));
    let (key, actor) = b2b_active(&f, &shared).await;
    b2b_row(&f);
    supply_register(&f, &shared, key, Some(actor.clone())).await;
    barrier_receipt(&f);
    let capture = SupplyCapture::new(&f, &runtime.path().join("abstain-retry-store"), true);
    let held_pg = pool.acquire().await.unwrap();
    let mut events =
        crate::services::discord::turn_completion_events::subscribe_turn_completion_events(&shared);
    let task = tokio::spawn({
        let shared = shared.clone();
        async move {
            let mut capture = capture;
            capture.poll(&shared).await;
            capture
        }
    });
    await_within(
        async {
            while shared
                .mailbox(key.channel_id)
                .snapshot()
                .await
                .cancel_token
                .is_some()
            {
                tokio::task::yield_now().await;
            }
        },
        WAIT_CAP,
    )
    .await;
    assert!(
        await_within(shared.turn_finalizer.native_scope(key, &actor), WAIT_CAP)
            .await
            .unwrap()
    );
    let row_path = crate::services::discord::inflight::inflight_state_path(
        &crate::services::discord::inflight::inflight_runtime_root().unwrap(),
        &ProviderKind::Claude,
        key.channel_id.get(),
    );
    let lock_path = row_path.with_extension("json.lock");
    std::fs::remove_file(&lock_path).unwrap();
    std::fs::create_dir(&lock_path).unwrap();
    drop(held_pg);
    let mut capture = await_within(task, WAIT_CAP).await.unwrap();
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
    assert!(row_path.is_file());
    assert!(
        !shared
            .turn_finalizer
            .native_settled(key, &actor)
            .await
            .unwrap()
    );
    while let Ok(event) = events.try_recv() {
        assert!(!event.queue_is_eligible());
    }
    std::fs::remove_dir(&lock_path).unwrap();
    capture.poll(&shared).await;
    assert!(!row_path.exists());
    assert!(
        shared
            .turn_finalizer
            .native_settled(key, &actor)
            .await
            .unwrap()
    );
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
    let mut eligible = 0;
    while let Ok(event) = events.try_recv() {
        eligible += usize::from(event.queue_is_eligible());
    }
    assert_eq!(eligible, 1);
    assert!(
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .outcome
            .is_none()
    );
    control_next_head(
        shared.mailbox(key.channel_id),
        key.channel_id.get(),
        runtime.path(),
    )
    .await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_barrier_boot_none_outcome_uses_current_execution_idle_pg() {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::services::tui_o::writer::binding::{BindingCause, BindingRecord};
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = runtime.path().join("runtime");
    let f = Fixture::at(root.join("injected_frames.json"), 81480463, true);
    supply_rows(&f, false, false);
    let original = b2b_shared(Some(pool.clone()));
    let (key, actor) = b2b_active(&f, &original).await;
    let row = b2b_row(&f);
    supply_register(&f, &original, key, Some(actor)).await;
    barrier_receipt(&f);
    let source = f.ticket.source.as_ref().unwrap();
    let bytes = std::fs::read(&source.transcript).unwrap();
    use sha2::Digest;
    let (_, projection) = crate::services::tui_o::writer::input_facts::native::Projection::reopen(
        SourceBinding {
            channel_id: f.ticket.channel_id,
            provider: ShadowProvider::Claude,
            source: SourceId {
                session_id: source.session_id.clone(),
                path: source.transcript.clone(),
                dev: source.file[0],
                ino: source.file[1],
            },
        },
        bytes.len() as u64,
        &hex::encode(sha2::Sha256::digest(&bytes)),
    )
    .unwrap();
    let proof = projection
        .unwrap()
        .analyze(&f.history.native_classification_registrations().unwrap())
        .unwrap()
        .barriers
        .remove(0);
    f.history.record_native_barrier(&proof).unwrap();
    let boot =
        crate::services::discord::turn_finalizer::native_prepare::BootInputs::prepare(&root, 2)
            .unwrap();
    let row_path = crate::services::discord::inflight::inflight_state_path(
        &crate::services::discord::inflight::inflight_runtime_root().unwrap(),
        &ProviderKind::Claude,
        f.ticket.channel_id,
    );
    std::fs::remove_file(&row_path).unwrap();
    let mut restored = b2b_shared(Some(pool.clone()));
    Arc::get_mut(&mut restored)
        .unwrap()
        .restart
        .current_generation = 2;
    boot.restore(&restored).await.unwrap();
    assert!(
        !restored
            .turn_finalizer
            .native_boot_ready(key.channel_id)
            .await
    );
    assert_eq!(restored.restart.global_active.load(Ordering::SeqCst), 0);
    let mut capture = SupplyCapture::new(&f, &runtime.path().join("abstain-boot-store"), true);
    let mut next = capture.bindings.events.lock().unwrap()[0].clone();
    next.seq = 2;
    next.execution_nonce = "incarnation-2".into();
    if let BindingRecord::Bound { old, cause, .. } = &mut next.record {
        *old = Some(SourceId {
            session_id: source.session_id.clone(),
            path: source.transcript.clone(),
            dev: source.file[0],
            ino: source.file[1],
        });
        *cause = BindingCause::Resume;
    }
    capture.bindings.events.lock().unwrap().push(next);
    capture.bindings.notice.send_replace(2);
    capture.sources.follow(&mut capture.writer).unwrap();
    let mut events =
        crate::services::discord::turn_completion_events::subscribe_turn_completion_events(
            &restored,
        );
    capture.poll(&restored).await;
    assert!(
        restored
            .turn_finalizer
            .native_boot_ready(key.channel_id)
            .await
    );
    assert!(
        restored
            .mailbox(key.channel_id)
            .snapshot()
            .await
            .cancel_token
            .is_none()
    );
    assert_eq!(restored.restart.global_active.load(Ordering::SeqCst), 0);
    assert!(
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .outcome
            .is_none()
    );
    assert!(!row_path.exists());
    assert_eq!(row.born_generation, 1);
    crate::services::discord::turn_finalizer::native_prepare::BootInputs::prepare(&root, 2)
        .unwrap()
        .restore(&restored)
        .await
        .unwrap();
    assert!(
        restored
            .turn_finalizer
            .native_boot_ready(key.channel_id)
            .await
    );
    capture.poll(&restored).await;
    let mut eligible = 0;
    while let Ok(event) = events.try_recv() {
        eligible += usize::from(event.queue_is_eligible());
    }
    assert_eq!(eligible, 1);
    control_next_head(
        restored.mailbox(key.channel_id),
        key.channel_id.get(),
        runtime.path(),
    )
    .await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_barrier_rebound_epoch_preserves_replacement_pg() {
    barrier_epoch_case(false).await;
}

#[tokio::test]
async fn native_8148_barrier_stale_idle_cannot_clean_after_resume_pg() {
    barrier_epoch_case(true).await;
}

async fn barrier_epoch_case(stale_binding: bool) {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::services::tui_o::writer::input_notices::NoticeOrigin;
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let f = Fixture::at(
        runtime.path().join("runtime/abstain-epoch.json"),
        81480464,
        true,
    );
    supply_rows(&f, false, false);
    let shared = b2b_shared(Some(pool.clone()));
    let (key, actor) = b2b_active(&f, &shared).await;
    let row = b2b_row(&f);
    supply_register(&f, &shared, key, Some(actor.clone())).await;
    barrier_receipt(&f);
    let (ack, rx) = oneshot::channel();
    shared
        .turn_finalizer
        .tx
        .send(
            crate::services::discord::turn_finalizer::actor_state::FinalizeMsg::NativeInputs {
                channel: key.channel_id,
                ack,
            },
        )
        .unwrap();
    let (inputs, _) = adk_test_support::test_support::wait::await_within(
        rx,
        adk_test_support::test_support::wait::WAIT_CAP,
    )
    .await
    .unwrap();
    let prepared_before = inputs
        .iter()
        .find(|p| p.ticket.key == f.ticket.key)
        .unwrap()
        .started_before;
    let capture = SupplyCapture::new(&f, &runtime.path().join("abstain-epoch-store"), true);
    let source = f.ticket.source.as_ref().unwrap();
    let bytes = std::fs::read(&source.transcript).unwrap();
    use sha2::Digest;
    let source_id = SourceId {
        session_id: source.session_id.clone(),
        path: source.transcript.clone(),
        dev: source.file[0],
        ino: source.file[1],
    };
    let binding = SourceBinding {
        channel_id: f.ticket.channel_id,
        provider: ShadowProvider::Claude,
        source: source_id.clone(),
    };
    let (reader, projection) =
        crate::services::tui_o::writer::input_facts::native::Projection::reopen(
            binding.clone(),
            bytes.len() as u64,
            &hex::encode(sha2::Sha256::digest(&bytes)),
        )
        .unwrap();
    let projection = projection.unwrap();
    assert!(projection.idle());
    assert_eq!(reader.read_through(), reader.file_len().unwrap());
    let registrations = f.history.native_classification_registrations().unwrap();
    let analysis = projection.analyze(&registrations).unwrap();
    assert!(analysis.evidence.is_empty());
    assert_eq!(analysis.barriers.len(), 1);
    f.history
        .record_native_barrier(&analysis.barriers[0])
        .unwrap();
    let observed = Observation {
        devices: Vec::new(),
        receipts: Vec::new(),
        binding,
        generation: shared.restart.current_generation,
        binding_seq: 1,
        revision: 1,
        through: bytes.len() as u64,
        registrations_fingerprint:
            crate::services::tui_o::writer::input_facts::native::registrations_fingerprint(
                &registrations,
            )
            .unwrap(),
        terminal: None,
        evidence: Vec::new(),
    };
    let origin = NoticeOrigin {
        record: crate::services::tui_o::shadow::SourceRange {
            source: source_id,
            start: 0,
            end: bytes.len() as u64,
        },
        logical_session: "fixture-pane".into(),
        binding_seq: 1,
        execution_nonce: "incarnation-1".into(),
    };
    let mut events =
        crate::services::discord::turn_completion_events::subscribe_turn_completion_events(&shared);
    let port = crate::services::discord::turn_finalizer::terminal_handler::native_supply::port(
        f.ticket.channel_id,
        shared.clone(),
        capture.bindings.clone(),
    );
    if stale_binding {
        let mut next = capture.bindings.events.lock().unwrap()[0].clone();
        next.seq = 2;
        next.execution_nonce = "incarnation-2".into();
        if let crate::services::tui_o::writer::binding::BindingRecord::Bound {
            old, cause, ..
        } = &mut next.record
        {
            *old = Some(observed.binding.source.clone());
            *cause = crate::services::tui_o::writer::binding::BindingCause::Resume;
        }
        capture.bindings.events.lock().unwrap().push(next);
        capture.bindings.notice.send_replace(2);
        let rejected = port
            .inner
            .abstain(
                observed.clone(),
                observed,
                (analysis.barriers.clone(), analysis.barriers),
                true,
                origin,
            )
            .await;
        assert!(rejected.is_err());
        assert!(Arc::ptr_eq(
            shared
                .mailbox(key.channel_id)
                .snapshot()
                .await
                .cancel_token
                .as_ref()
                .unwrap(),
            &actor
        ));
        assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 1);
        assert_eq!(
            serde_json::to_value(
                crate::services::discord::inflight::load_inflight_state_read_only(
                    &ProviderKind::Claude,
                    key.channel_id.get()
                )
                .unwrap()
            )
            .unwrap(),
            serde_json::to_value(row).unwrap()
        );
        assert!(
            shared
                .turn_finalizer
                .native_scope(key, &actor)
                .await
                .unwrap()
        );
        assert!(
            !shared
                .turn_finalizer
                .native_settled(key, &actor)
                .await
                .unwrap()
        );
        assert!(
            f.history
                .native_settlement("native-fixture", &f.ticket)
                .unwrap()
                .outcome
                .is_none()
        );
        while let Ok(event) = events.try_recv() {
            assert!(!event.queue_is_eligible());
        }
        pool.close().await;
        db.drop().await;
        return;
    }
    let mut pending = port.inner.abstain(
        observed.clone(),
        observed,
        (analysis.barriers.clone(), analysis.barriers),
        true,
        origin,
    );
    assert!(futures::poll!(pending.as_mut()).is_pending());
    assert!(
        adk_test_support::test_support::wait::await_within(
            shared.turn_finalizer.native_scope(key, &actor),
            adk_test_support::test_support::wait::WAIT_CAP
        )
        .await
        .unwrap()
    );
    assert!(futures::poll!(pending.as_mut()).is_pending());
    adk_test_support::test_support::wait::await_within(
        shared.mailbox(key.channel_id).snapshot(),
        adk_test_support::test_support::wait::WAIT_CAP,
    )
    .await;
    assert!(futures::poll!(pending.as_mut()).is_pending());
    assert!(
        adk_test_support::test_support::wait::await_within(
            shared.turn_finalizer.native_scope(key, &actor),
            adk_test_support::test_support::wait::WAIT_CAP
        )
        .await
        .unwrap()
    );
    let mailbox = shared.mailbox(key.channel_id);
    let old = crate::services::discord::mailbox_finish::mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion(
        &shared, &ProviderKind::Claude, key.channel_id, key.user_msg_id.into(), actor.turn_nonce().map(str::to_owned),
        std::time::Instant::now(), Some(actor.clone())).await;
    assert!(old.removed_token.is_some());
    mailbox
        .restore_active_turn(
            actor.clone(),
            poise::serenity_prelude::UserId::new(7),
            key.user_msg_id.into(),
        )
        .await;
    shared.restart.global_active.store(1, Ordering::SeqCst);
    let refused = crate::services::discord::mailbox_finish::mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion(
        &shared, &ProviderKind::Claude, key.channel_id, key.user_msg_id.into(), actor.turn_nonce().map(str::to_owned),
        prepared_before, Some(actor.clone())).await;
    assert!(
        refused.removed_token.is_none(),
        "the original native cutoff must protect the new epoch"
    );
    let result = adk_test_support::test_support::wait::await_within(
        pending,
        adk_test_support::test_support::wait::WAIT_CAP,
    )
    .await;
    let actual = mailbox.snapshot().await;
    let row_after = crate::services::discord::inflight::load_inflight_state_read_only(
        &ProviderKind::Claude,
        key.channel_id.get(),
    );
    println!(
        "ABSTAIN_EPOCH result={result:?} actor_present={} counter={} row_present={}",
        actual.cancel_token.is_some(),
        shared.restart.global_active.load(Ordering::SeqCst),
        row_after.is_some()
    );
    assert!(
        actual
            .cancel_token
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &actor)),
        "abstain released a rebound epoch"
    );
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 1);
    assert_eq!(
        serde_json::to_value(row_after.unwrap()).unwrap(),
        serde_json::to_value(row).unwrap()
    );
    assert!(
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .outcome
            .is_none()
    );
    while let Ok(event) = events.try_recv() {
        assert!(!event.queue_is_eligible());
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_barrier_full_tail_keeps_capture_through_pg() {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use std::io::Write;
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for (n, tail) in [
        serde_json::json!({"type":"file-history-snapshot","snapshot":{}}),
        serde_json::json!({"type":"system","subtype":"turn_duration"}),
    ]
    .into_iter()
    .enumerate()
    {
        let f = Fixture::at(
            runtime.path().join(format!("runtime/full-tail-{n}.json")),
            81480501 + n as u64,
            true,
        );
        supply_rows(&f, false, false);
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&f.ticket.source.as_ref().unwrap().transcript)
                .unwrap(),
            "{tail}"
        )
        .unwrap();
        let shared = b2b_shared(Some(pool.clone()));
        let (key, actor) = b2b_active(&f, &shared).await;
        b2b_row(&f);
        supply_register(&f, &shared, key, Some(actor.clone())).await;
        barrier_receipt(&f);
        let mut events =
            crate::services::discord::turn_completion_events::subscribe_turn_completion_events(
                &shared,
            );
        let mut capture =
            SupplyCapture::new(&f, &runtime.path().join(format!("tail-store-{n}")), true);
        capture.poll(&shared).await;
        let settled = f
            .history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap();
        assert!(
            settled.barrier("native-fixture").unwrap().is_some(),
            "complete capture must persist its barrier: {tail}"
        );
        assert!(settled.outcome.is_none());
        assert!(
            shared
                .turn_finalizer
                .native_settled(key, &actor)
                .await
                .unwrap()
        );
        assert!(
            shared
                .mailbox(key.channel_id)
                .snapshot()
                .await
                .cancel_token
                .is_none()
        );
        assert!(
            crate::services::discord::inflight::load_inflight_state_read_only(
                &ProviderKind::Claude,
                key.channel_id.get()
            )
            .is_none()
        );
        assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
        let mut eligible = 0;
        while let Ok(event) = events.try_recv() {
            eligible += usize::from(event.queue_is_eligible());
        }
        assert_eq!(eligible, 1);
        let before =
            std::fs::read(runtime.path().join(format!("runtime/full-tail-{n}.json"))).unwrap();
        capture.poll(&shared).await;
        assert_eq!(
            std::fs::read(runtime.path().join(format!("runtime/full-tail-{n}.json"))).unwrap(),
            before
        );
        assert!(events.try_recv().is_err());
        assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_barrier_ambiguous_follower_supply_rechecks_before_marker_pg() {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::services::tui_o::writer::{
        input_facts::native::{Observation, Projection, registrations_fingerprint},
        input_notices::NoticeOrigin,
    };
    use sha2::Digest;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for cold in [false, true] {
        for follower_first in [false, true] {
            let label = format!("{cold}-{follower_first}");
            let channel = 81480510 + u64::from(cold) * 2 + u64::from(follower_first);
            let f = Fixture::at(
                runtime
                    .path()
                    .join(format!("runtime/ambiguous-{label}.json")),
                channel,
                true,
            );
            let mut input = f.input.clone();
            input["identity"]["primary"] = (channel + 20).into();
            input["identity"]["sources"][0]["message_id"] = (channel + 20).into();
            input["attempt"]["nonce"] = "follower-attempt".into();
            input["payload"]["frame"] = "follower request".into();
            let source = f.ticket.source.as_ref().unwrap();
            if cold {
                input["attempt"]["source"] = serde_json::json!({"kind":"pre_source","expected_session_id":"native","expected_transcript":source.transcript,"binding_watermark":null});
            }
            f.history.prepare("native-fixture", &input).unwrap();
            let mut ticket = f.ticket.clone();
            ticket.key =
                serde_json::json!({"identity":input["identity"],"attempt":input["attempt"]});
            ticket.owning_episode = None;
            if cold {
                ticket.source = None;
            }
            f.history.prepare_native("native-fixture", &ticket).unwrap();
            let follower = Fixture {
                history: f.history.clone(),
                ticket,
                input,
            };
            let rows = [
                serde_json::json!({"type":"user","uuid":"own","sessionId":"native","message":{"content":"한국어 원본 입력"}}),
                serde_json::json!({"type":"user","uuid":"follower","sessionId":"native","message":{"content":[{"type":"text","text":"follower request"},{"type":"image"}]}}),
                serde_json::json!({"type":"system","subtype":"turn_duration"}),
                serde_json::json!({"type":"user","uuid":"foreign","sessionId":"native","message":{"content":"foreign request"}}),
                serde_json::json!({"type":"system","subtype":"turn_duration"}),
            ];
            std::fs::write(
                &source.transcript,
                rows.iter().map(|r| format!("{r}\n")).collect::<String>(),
            )
            .unwrap();
            let shared = b2b_shared(Some(pool.clone()));
            let (key, actor) = b2b_active(&f, &shared).await;
            b2b_row(&f);
            supply_register(&f, &shared, key, Some(actor)).await;
            supply_register(
                &follower,
                &shared,
                TurnKey::new(key.channel_id, channel + 20, 1),
                None,
            )
            .await;
            barrier_receipt(&f);
            let mut capture = SupplyCapture::new(
                &f,
                &runtime.path().join(format!("ambiguous-store-{label}")),
                true,
            );
            let bytes = std::fs::read(&source.transcript).unwrap();
            let binding = SourceBinding {
                channel_id: channel,
                provider: ShadowProvider::Claude,
                source: SourceId {
                    session_id: source.session_id.clone(),
                    path: source.transcript.clone(),
                    dev: source.file[0],
                    ino: source.file[1],
                },
            };
            let (_, projection) = Projection::reopen(
                binding.clone(),
                bytes.len() as u64,
                &hex::encode(sha2::Sha256::digest(&bytes)),
            )
            .unwrap();
            let projection = projection.unwrap();
            let pending = projection
                .analyze(&f.history.native_classification_registrations().unwrap())
                .unwrap();
            assert!(!pending.evidence.iter().any(|e| e.ticket == f.ticket));
            assert!(
                pending.barriers.is_empty(),
                "unresolved follower must not commit a permanent barrier"
            );
            capture.poll(&shared).await;
            let saved = f
                .history
                .native_settlement("native-fixture", &f.ticket)
                .unwrap();
            assert!(saved.barrier("native-fixture").unwrap().is_none());
            assert!(saved.outcome.is_none());
            if cold {
                f.history
                    .bind("native-fixture", &follower.ticket.key, source)
                    .unwrap();
            }
            assert_eq!(
                f.history.receipt(
                    "native-fixture",
                    &follower.ticket.key,
                    (
                        &source.transcript,
                        0,
                        "user",
                        Some("follower"),
                        "follower request"
                    )
                ),
                Some(true)
            );
            let port =
                crate::services::discord::turn_finalizer::terminal_handler::native_supply::port(
                    channel,
                    shared.clone(),
                    capture.bindings.clone(),
                );
            let origin = NoticeOrigin {
                record: crate::services::tui_o::shadow::SourceRange {
                    source: binding.source.clone(),
                    start: 0,
                    end: bytes.len() as u64,
                },
                logical_session: "fixture-pane".into(),
                binding_seq: 1,
                execution_nonce: "incarnation-1".into(),
            };
            let order = if follower_first {
                [&follower, &f]
            } else {
                [&f, &follower]
            };
            let first_close = rows[..3]
                .iter()
                .map(|r| format!("{r}\n").len() as u64)
                .sum::<u64>();
            for input in order {
                let snapshot = port.inner.snapshot(origin.clone()).await.unwrap();
                let analysis = projection.analyze(&snapshot.registrations).unwrap();
                assert!(analysis.barriers.is_empty());
                let index = analysis
                    .evidence
                    .iter()
                    .position(|e| e.ticket.key == input.ticket.key)
                    .unwrap();
                assert_eq!(analysis.evidence[index].range.1, first_close);
                let observation = Observation {
                    devices: Vec::new(),
                    receipts: Vec::new(),
                    terminal: None,
                    binding: binding.clone(),
                    generation: snapshot.generation,
                    binding_seq: 1,
                    revision: 1,
                    through: bytes.len() as u64,
                    registrations_fingerprint: registrations_fingerprint(&snapshot.registrations)
                        .unwrap(),
                    evidence: analysis.evidence,
                };
                port.inner
                    .abstain(
                        observation.clone(),
                        observation.clone(),
                        (analysis.barriers.clone(), analysis.barriers),
                        false,
                        origin.clone(),
                    )
                    .await
                    .unwrap();
                assert!(
                    port.inner
                        .offer(observation.clone(), observation, index, origin.clone())
                        .await
                        .unwrap()
                );
                let bound_ticket = input
                    .history
                    .native_classification_registrations()
                    .unwrap()
                    .into_iter()
                    .find(|r| r.ticket.key == input.ticket.key)
                    .unwrap()
                    .ticket;
                let bound = input
                    .history
                    .native_boot_record("native-fixture", &bound_ticket)
                    .unwrap();
                assert_eq!(
                    bound.settlement.outcome.as_ref().unwrap().disposition,
                    Disposition::Executed
                );
                assert!(
                    bound
                        .settlement
                        .barrier("native-fixture")
                        .unwrap()
                        .is_none()
                );
            }
        }
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_receipt_actual_o_capture_settles_without_fixture_receipt_pg() {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::services::tui_o::shadow::capture::io_trace;
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let f = Fixture::at(
        runtime.path().join("runtime/supply-live.json"),
        81489870,
        true,
    );
    let own_end = supply_rows(&f, false, true);
    let shared = b2b_shared(Some(pool.clone()));
    let (key, actor) = b2b_active(&f, &shared).await;
    let own_row = b2b_row(&f);
    use sha2::Digest;
    let bytes = std::fs::read(&f.ticket.source.as_ref().unwrap().transcript).unwrap();
    let prefix_hash = hex::encode(sha2::Sha256::digest(&bytes[..own_end as usize]));
    io_trace::take();
    println!("NATIVE_PREFIX_PHASE baseline begin");
    let baseline = SupplyCapture::resume_at(
        &f,
        &runtime.path().join("supply-baseline-store"),
        false,
        own_end,
        prefix_hash.clone(),
    );
    println!("NATIVE_PREFIX_PHASE baseline end");
    let baseline_io = io_trace::take();
    drop(baseline);
    println!("NATIVE_PREFIX_PHASE projection begin");
    let mut capture = SupplyCapture::resume_at(
        &f,
        &runtime.path().join("supply-store"),
        true,
        own_end,
        prefix_hash,
    );
    println!("NATIVE_PREFIX_PHASE projection end");
    let projection_io = io_trace::take();
    assert_eq!(baseline_io, projection_io);
    println!("NATIVE_PREFIX_IO baseline={baseline_io:?} projection={projection_io:?}");
    let port = crate::services::discord::turn_finalizer::terminal_handler::native_supply::port(
        f.ticket.channel_id,
        shared.clone(),
        capture.bindings.clone(),
    );
    io_trace::take();
    println!("NATIVE_PREFIX_PHASE facts begin");
    capture.sources.offer_native(&port).await;
    assert!(
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .outcome
            .is_none()
    );
    supply_register(&f, &shared, key, Some(actor.clone())).await;
    let mut events =
        crate::services::discord::turn_completion_events::subscribe_turn_completion_events(&shared);
    capture.sources.offer_native(&port).await;
    let settlement = f
        .history
        .native_settlement("native-fixture", &f.ticket)
        .unwrap();
    assert_eq!(
        settlement.outcome.as_ref().unwrap().disposition,
        Disposition::Executed
    );
    assert_eq!(
        settlement.outcome.as_ref().unwrap().range.unwrap()[1],
        own_end
    );
    assert!(settlement.cleanup_complete);
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
    assert!(
        shared
            .mailbox(key.channel_id)
            .snapshot()
            .await
            .cancel_token
            .is_none()
    );
    assert!(
        crate::services::discord::inflight::load_inflight_state_read_only(
            &ProviderKind::Claude,
            key.channel_id.get()
        )
        .is_none()
    );
    assert!(events.try_recv().unwrap().queue_is_eligible());
    assert!(
        shared
            .turn_finalizer
            .native_settled(key, &actor)
            .await
            .unwrap()
    );
    let mut legacy_body = "external input 0\nexternal input 1\nexternal input 2".to_string();
    assert!(
        crate::services::discord::turn_bridge::native_input::reject_legacy_body(
            &shared,
            &ProviderKind::Claude,
            &own_row,
            &actor,
            &mut legacy_body
        )
        .await
    );
    assert!(legacy_body.is_empty());
    assert!(
        crate::services::discord::turn_bridge::native_input::neutral_exit(
            &shared,
            &ProviderKind::Claude,
            &own_row,
            &actor
        )
        .await
    );
    let before = std::fs::read(runtime.path().join("runtime/supply-live.json")).unwrap();
    capture.sources.offer_native(&port).await;
    assert!(events.try_recv().is_err());
    assert_eq!(
        std::fs::read(runtime.path().join("runtime/supply-live.json")).unwrap(),
        before
    );
    assert!(io_trace::take().is_empty());
    println!("NATIVE_PREFIX_PHASE facts end");
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_8148_receipt_visible_unconfirmed_live_pending_pg() {
    receipt_visible_unconfirmed(true, false).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_8148_receipt_visible_unconfirmed_barrier_pg() {
    receipt_visible_unconfirmed(false, false).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_8148_receipt_visible_unconfirmed_boot_pg() {
    receipt_visible_unconfirmed(true, true).await;
}
async fn receipt_visible_unconfirmed(strict: bool, boot: bool) {
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::services::discord::runtime_store::durable_publish::flush_probe::{
        Plan, Step, Watch,
    };
    use std::sync::atomic::Ordering;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let path = runtime.path().join("runtime/injected_frames.json");
    let f = Fixture::at(path.clone(), if strict { 81489982 } else { 81489983 }, true);
    supply_rows(&f, false, strict);
    let mut shared = b2b_shared(Some(pool.clone()));
    let channel = ChannelId::new(f.ticket.channel_id);
    let actor = if boot {
        b2b_row(&f);
        f.history
            .note_native_any_key("native-fixture", &f.ticket)
            .unwrap();
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = 2;
        crate::services::discord::turn_finalizer::native_prepare::BootInputs::prepare(
            &runtime.path().join("runtime"),
            2,
        )
        .unwrap()
        .restore(&shared)
        .await
        .unwrap();
        None
    } else {
        let (key, actor) = b2b_active(&f, &shared).await;
        b2b_row(&f);
        supply_register(&f, &shared, key, Some(actor.clone())).await;
        Some(actor)
    };
    let mut capture = SupplyCapture::new(&f, &runtime.path().join("unconfirmed-store"), true);
    let port = crate::services::discord::turn_finalizer::terminal_handler::native_supply::port(
        f.ticket.channel_id,
        shared.clone(),
        capture.bindings.clone(),
    );
    let mut events =
        crate::services::discord::turn_completion_events::subscribe_turn_completion_events(&shared);
    {
        let _fault = Watch::new(
            path.parent().unwrap(),
            Plan {
                fail: vec![Step::ParentSync],
                block: None,
            },
        );
        // First poll publishes the Event but receives no durable ACK. Later polls see it,
        // skip the receipt candidate, and exercise fresh submission and retained-job retry.
        for poll in 0..3 {
            capture.sources.offer_native(&port).await;
            let reopened =
                crate::services::tui_input::human_frame::history::v2::Registry::at(path.clone());
            assert_eq!(
                reopened.native_classification_registrations().unwrap()[0].receipts,
                vec!["own"],
                "poll {poll}"
            );
            let saved = reopened
                .native_settlement("native-fixture", &f.ticket)
                .unwrap();
            assert!(saved.outcome.is_none(), "poll {poll}: {saved:?}");
            assert!(
                saved.barrier("native-fixture").unwrap().is_none(),
                "poll {poll}"
            );
            assert_eq!(
                shared.restart.global_active.load(Ordering::SeqCst),
                if boot { 0 } else { 1 }
            );
            assert!(
                crate::services::discord::inflight::load_inflight_state_read_only(
                    &ProviderKind::Claude,
                    channel.get()
                )
                .is_some()
            );
            let current_actor = shared.mailbox(channel).snapshot().await.cancel_token;
            if let Some(actor) = &actor {
                assert!(Arc::ptr_eq(current_actor.as_ref().unwrap(), actor));
            } else {
                assert!(current_actor.is_none());
            }
            assert!(events.try_recv().is_err());
        }
    }
    {
        use crate::services::discord::runtime_store::durable_publish::flush_probe::Gate;
        use adk_test_support::test_support::wait::{
            WAIT_CAP, await_within, join_within, recv_within,
        };
        use futures::FutureExt;
        let gate = Arc::new(Gate::default());
        let _fault = Watch::new(
            path.parent().unwrap(),
            Plan {
                fail: vec![Step::ParentSync],
                block: Some(gate.clone()),
            },
        );
        let (poke, ready) = tokio::sync::oneshot::channel();
        let (reply, response) = std::sync::mpsc::channel();
        let worker_port = port.clone();
        // A blocked receipt flush must leave its source's executor free for another task.
        let worker = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let peer = tokio::spawn(async move {
                        ready.await.unwrap();
                        let _ = reply.send(());
                    });
                    capture.sources.offer_native(&worker_port).await;
                    await_within(peer, WAIT_CAP).await.unwrap();
                });
            capture
        });
        let entered = gate.clone();
        let entered = tokio::task::spawn_blocking(move || entered.wait_entered(WAIT_CAP));
        let responsive = std::panic::AssertUnwindSafe(async {
            assert!(await_within(entered, WAIT_CAP).await.unwrap());
            poke.send(()).unwrap();
            await_within(
                tokio::task::spawn_blocking(move || recv_within(&response, WAIT_CAP / 4)),
                WAIT_CAP,
            )
            .await
            .unwrap();
        })
        .catch_unwind()
        .await;
        gate.release();
        capture = await_within(
            tokio::task::spawn_blocking(move || join_within(worker, WAIT_CAP)),
            WAIT_CAP,
        )
        .await
        .unwrap();
        assert!(
            responsive.is_ok(),
            "unconfirmed receipt flush occupied its executor"
        );
        let saved = f
            .history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap();
        assert!(saved.outcome.is_none());
        assert!(saved.barrier("native-fixture").unwrap().is_none());
        assert!(events.try_recv().is_err());
    }
    capture.sources.offer_native(&port).await;
    let saved = f
        .history
        .native_settlement("native-fixture", &f.ticket)
        .unwrap();
    if strict {
        assert_eq!(saved.outcome.unwrap().disposition, Disposition::Executed);
    } else {
        assert!(saved.outcome.is_none());
        assert!(saved.barrier("native-fixture").unwrap().is_some());
    }
    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
    assert!(
        shared
            .mailbox(channel)
            .snapshot()
            .await
            .cancel_token
            .is_none()
    );
    assert!(
        crate::services::discord::inflight::load_inflight_state_read_only(
            &ProviderKind::Claude,
            channel.get()
        )
        .is_none()
    );
    let mut eligible = 0;
    let mut released = 0;
    while let Ok(event) = events.try_recv() {
        if event.queue_is_eligible() {
            eligible += 1;
        } else {
            released += 1;
        }
    }
    assert_eq!(eligible, 1);
    assert_eq!(released, usize::from(!strict));
    capture.sources.offer_native(&port).await;
    assert!(events.try_recv().is_err());
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_receipt_live_and_boot_resume_without_manual_event_pg() {
    for execution in ["incarnation-1", "incarnation-2"] {
        for boot in [false, true] {
            supply_resume_binding_receipt(execution, boot, false, false).await;
        }
    }
}

#[path = "native_completion_tests.rs"]
mod completion;
#[path = "native_terminal_tests.rs"]
mod terminal;

#[path = "native_receipt_tests.rs"]
mod native_receipt_tests;

#[path = "native_memo_port_tests.rs"]
mod memo_port;

mod renumber {
    //! Re-pinning a writer source keeps its captured prefix across a synthetic device change.
    //! The native history continues to stat the fixture file on its actual device.
    use super::*;
    use crate::services::tui_o::writer::binding::{
        BindingCause, BindingEvent, BindingEvidence, BindingRecord, BindingTarget,
    };

    /// Separates the fixture’s stored or reported writer device from the OS device.
    const STORED: u64 = 1 << 40;

    /// The re-pin a same-session hook logs once its stat finds the pinned file under a new dev.
    fn repin(channel: u64, old: &SourceId, new: &SourceId) -> BindingEvent {
        BindingEvent {
            seq: 2,
            channel_id: channel,
            provider: ShadowProvider::Claude,
            tmux_session: "fixture-pane".into(),
            execution_nonce: "incarnation-1".into(),
            committed_at: chrono::Utc::now(),
            record: BindingRecord::Bound {
                old: Some(old.clone()),
                new: BindingTarget::Source(new.clone()),
                cause: BindingCause::SameSessionVerified,
                parent_hint: None,
                evidence: BindingEvidence {
                    hook_event: "user_prompt_submit".into(),
                    received_at: chrono::Utc::now(),
                    reclaims: false,
                },
            },
        }
    }

    #[tokio::test]
    async fn hook_refresh_applies_a_renumber_and_settles_the_native_turn_pg() {
        use crate::db::auto_queue::test_support::TestPostgresDb;
        use sha2::Digest;
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let channel = 723_841;
        {
            let path = runtime.path().join("runtime/renumber.json");
            let f = Fixture::at(path, channel, true);
            let own_end = supply_rows(&f, false, true);
            let s = f.ticket.source.as_ref().unwrap();
            let bytes = std::fs::read(&s.transcript).unwrap();
            let prefix = hex::encode(sha2::Sha256::digest(&bytes[..own_end as usize]));
            let shared = b2b_shared(Some(pool.clone()));
            let (key, actor) = b2b_active(&f, &shared).await;
            b2b_row(&f);
            let root = runtime.path().join("renumber-store");
            let stored = s.file[0] ^ STORED;
            let mut capture =
                SupplyCapture::resume_at_dev(&f, &root, true, (own_end, prefix), stored);
            supply_register(&f, &shared, key, Some(actor)).await;
            capture.poll(&shared).await;
            assert!(
                f.history
                    .native_settlement("native-fixture", &f.ticket)
                    .unwrap()
                    .outcome
                    .is_none()
            );
            let id = |dev| SourceId {
                session_id: s.session_id.clone(),
                path: s.transcript.clone(),
                dev,
                ino: s.file[1],
            };
            let old_cursor = capture.writer.store().cursor(&id(stored)).unwrap().clone();
            let owed = capture.owed.len();
            let event = repin(channel, &id(stored), &id(s.file[0]));
            capture.bindings.events.lock().unwrap().push(event);
            capture.bindings.notice.send_replace(2);
            capture.poll(&shared).await;
            assert_eq!(
                capture.writer.store().binding_checkpoint().unwrap(),
                Some(2)
            );
            let settled = f.history.native_settlement("native-fixture", &f.ticket);
            let settled = settled.unwrap();
            assert_eq!(
                settled.outcome.map(|o| o.disposition),
                Some(Disposition::Executed)
            );
            assert!(settled.cleanup_complete);
            let row = crate::services::discord::inflight::load_inflight_state_read_only(
                &ProviderKind::Claude,
                channel,
            );
            assert!(row.is_none());
            let mut cursors = capture.writer.store().cursors();
            let cursor = cursors.next().unwrap();
            assert!(cursors.next().is_none());
            assert_eq!(cursor.source, id(s.file[0]));
            assert_eq!(cursor.captured_through, old_cursor.captured_through);
            assert_eq!(cursor.prefix_hash, old_cursor.prefix_hash);
            assert_eq!(capture.owed.len(), owed);
        }
        pool.close().await;
        db.drop().await;
    }

    /// Restarts the application with the same execution nonce and a writer-only stat shift.
    #[tokio::test]
    async fn hook_refresh_settles_the_original_keyed_ticket_after_boot_pg() {
        use crate::db::auto_queue::test_support::TestPostgresDb;
        use crate::services::tui_o::shadow::{binding_reader::source_id_for, capture::renumber};
        use sha2::Digest;
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let root = runtime.path().join("runtime");
        let f = Fixture::at(root.join("injected_frames.json"), 723_842, true);
        let source = f.ticket.source.as_ref().unwrap();
        supply_rows(&f, false, true);
        f.history
            .note_native_any_key("native-fixture", &f.ticket)
            .unwrap();
        b2b_row(&f);
        let peer = Fixture::at(root.join("peer.json"), 723_843, true);
        let peer_row = b2b_row(&peer);
        let bytes = std::fs::read(&source.transcript).unwrap();
        let prefix = hex::encode(sha2::Sha256::digest(&bytes));
        let store = runtime.path().join("old-ticket-store");
        let mut previous =
            SupplyCapture::resume_at(&f, &store, true, bytes.len() as u64, prefix.clone());
        let old = source_id_for(&source.session_id, &source.transcript).unwrap();
        assert_eq!([old.dev, old.ino], source.file);
        assert_eq!(
            previous.writer.store().cursor(&old).unwrap().prefix_hash,
            prefix
        );
        drop(previous);

        let shifted = renumber::shift(&source.transcript, STORED);
        let current = source_id_for(&source.session_id, &source.transcript).unwrap();
        assert_ne!(old.dev, current.dev);
        let mut shared = b2b_shared(Some(pool.clone()));
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = 2;
        crate::services::discord::turn_finalizer::native_prepare::BootInputs::prepare(&root, 2)
            .unwrap()
            .restore(&shared)
            .await
            .unwrap();
        let mut capture =
            SupplyCapture::resume_at(&f, &store, true, bytes.len() as u64, prefix.clone());
        let event = repin(f.ticket.channel_id, &old, &current);
        capture.bindings.events.lock().unwrap().push(event);
        capture.bindings.notice.send_replace(2);
        let owed = capture.owed.len();
        capture.poll(&shared).await;
        let saved = || {
            f.history
                .native_settlement("native-fixture", &f.ticket)
                .unwrap()
        };
        let first = saved();
        assert_eq!(first.ticket, f.ticket);
        assert_eq!(
            first.outcome.as_ref().map(|outcome| &outcome.disposition),
            Some(&Disposition::Executed)
        );
        assert!(first.cleanup_complete);
        capture.poll(&shared).await;
        assert_eq!(saved().outcome, first.outcome);
        assert_eq!(capture.owed.len(), owed);
        assert_eq!(
            capture.writer.store().cursor(&current).unwrap().prefix_hash,
            prefix
        );
        assert!(capture.writer.store().cursor(&old).is_none());
        let load = |channel| {
            crate::services::discord::inflight::load_inflight_state_read_only(
                &ProviderKind::Claude,
                channel,
            )
        };
        assert!(load(f.ticket.channel_id).is_none());
        assert_eq!(
            load(peer.ticket.channel_id).unwrap().turn_nonce,
            peer_row.turn_nonce
        );
        drop(shifted);
        pool.close().await;
        db.drop().await;
    }
}

mod native_reaction_b2b_tests {
    use super::*;
    use crate::config::TestRuntimeRootGuard;
    use crate::services::discord::{
        inflight,
        outbound::{
            completed_turn_ledger::o_pending, native_reaction::store,
            o_delivery_evidence::tests::Lease, o_writer_io::GatewayPort,
        },
        placeholder_sweeper::run_first_tick_for_test,
        restart_report::{self, RestartAttempt, RestartFailure, RestartReportState},
        tmux::tmux_watcher::path_b_complete_for_test,
        tui_prompt_relay::relay_e2e::discord_mock::{self, BOT_ID, DiscordMockState},
        turn_view_reconciler::{self as reactions, TurnViewTarget},
    };
    use crate::services::tui_o::{
        ownership::OwnershipGate,
        shadow::{
            CaptureOutcome, CaptureSource, UnitKind, binding_reader::source_id_for,
            capture::SourceCapture,
        },
        store::{InitSource, Initialized, OStore, StoreConfig},
        writer::{
            WriterAlarm,
            deliver::{ChannelWriter, Step},
            host::test_io::Alarms,
            pieces::{Derived, UnitDeriver},
        },
    };
    use poise::serenity_prelude::{Http, HttpBuilder, MessageId};
    use serde_json::{Value, json};
    use std::{fs, io::Write, path::PathBuf};

    const NS: &str = "native-fixture";
    const EPOCH: i64 = 1_420_070_400_000;
    const PREFIX_CAP: u64 = 64 * 1024 * 1024;

    fn answer(id: &str) -> Value {
        json!({"type":"assistant","uuid":id,"sessionId":"native","apiBlockIndex":0,
            "message":{"id":id,"role":"assistant","content":[{"type":"text","text":id}]}})
    }

    fn user(id: &str, prompt: &str) -> Value {
        json!({"type":"user","uuid":id,"sessionId":"native","message":{"content":prompt}})
    }

    fn result(is_error: bool) -> Value {
        json!({"type":"result","subtype":if is_error { "error_during_execution" } else { "success" },
            "is_error":is_error,"sessionId":"native"})
    }

    struct Lane {
        runtime: TestRuntimeRootGuard,
        server: tokio::task::JoinHandle<()>,
        discord: DiscordMockState,
        http: Arc<Http>,
        input: Fixture,
        shared: Arc<SharedData>,
    }

    impl Lane {
        async fn new() -> Self {
            let runtime = TestRuntimeRootGuard::with_isolated_config();
            let message = ((chrono::Utc::now().timestamp_millis() - EPOCH) as u64) << 22;
            let input = Fixture::at(
                runtime.path().join("runtime/injected_frames.json"),
                message - 1,
                true,
            );
            let discord = DiscordMockState::new();
            discord.allow_channel(input.ticket.channel_id);
            let (proxy, _, server) = discord_mock::start(discord.clone()).await;
            let http = Arc::new(
                HttpBuilder::new("test-token")
                    .proxy(proxy)
                    .ratelimiter_disabled(true)
                    .build(),
            );
            let shared = b2b_shared(None);
            Self {
                runtime,
                server,
                discord,
                http,
                input,
                shared,
            }
        }

        fn target(&self) -> TurnViewTarget {
            TurnViewTarget::intake_user_message(
                ChannelId::new(self.input.ticket.channel_id),
                MessageId::new(
                    self.input
                        .ticket
                        .owning_episode
                        .as_ref()
                        .unwrap()
                        .user_message_id,
                ),
            )
        }

        fn work_path(&self) -> PathBuf {
            let episode = self.input.ticket.owning_episode.as_ref().unwrap();
            store::path(
                self.runtime.path(),
                self.input.ticket.channel_id,
                episode.user_message_id,
                &episode.turn_nonce,
            )
        }

        fn work(&self) -> store::Work {
            serde_json::from_slice(
                &fs::read(self.work_path()).expect("native b2b owes a durable reaction"),
            )
            .unwrap()
        }

        fn transcript(&self, large: bool, before_opener: &[Value], after_opener: &[Value]) -> u64 {
            let path = &self.input.ticket.source.as_ref().unwrap().transcript;
            let mut file = fs::File::create(path).unwrap();
            let mut opener = 0;
            if large {
                // Full capture sees valid records, while O only spools the new run.
                let padding = format!(
                    "{}\n",
                    json!({"type":"file-history-snapshot","data":"x".repeat(512 * 1024)})
                );
                while opener <= PREFIX_CAP {
                    file.write_all(padding.as_bytes()).unwrap();
                    opener += padding.len() as u64;
                }
            }
            for row in before_opener {
                let line = format!("{row}\n");
                file.write_all(line.as_bytes()).unwrap();
                opener += line.len() as u64;
            }
            writeln!(file, "{}", user("own", "한국어 원본 입력")).unwrap();
            for row in after_opener {
                writeln!(file, "{row}").unwrap();
            }
            opener
        }

        /// A joined prompt is its own queued input, confirmed by its native row.
        fn follower(&self, row: &Value, message: u64) {
            let (history, mut ticket) = (&self.input.history, self.input.ticket.clone());
            let mut input = self.input.input.clone();
            input["identity"]["primary"] = message.into();
            input["identity"]["sources"][0]["message_id"] = message.into();
            input["attempt"]["nonce"] = format!("attempt-{message}").into();
            input["payload"]["frame"] = row["message"]["content"].clone();
            ticket.key = json!({"identity":input["identity"],"attempt":input["attempt"]});
            ticket.owning_episode = None;
            history.prepare(NS, &input).unwrap();
            history.prepare_native(NS, &ticket).unwrap();
            let path = &ticket.source.as_ref().unwrap().transcript;
            let text = row["message"]["content"].as_str().unwrap();
            let native = (path.as_path(), 0, "user", row["uuid"].as_str(), text);
            assert_eq!(history.receipt(NS, &ticket.key, native), Some(true));
        }

        async fn admit(&self, opener: u64) -> NativeCleanup {
            let target = self.target();
            let start = reactions::note_intake_turn_started_current_with_attempt(
                &self.shared,
                &self.http,
                target.channel_id,
                target.message_id,
                "intake_start",
            )
            .await;
            assert!(
                start.attempt().is_some(),
                "intake registered its start attempt"
            );
            let (key, actor) = b2b_active(&self.input, &self.shared).await;
            b2b_row(&self.input);
            let prepared = NativePrepared::capture(
                &self.input.history,
                NS,
                self.input.ticket.clone(),
                key,
                Some(actor),
                &self.shared,
            )
            .await
            .unwrap();
            prepared.any_key(&self.input.history).unwrap();
            let batch = b2b_observation(&self.input, opener);
            let work = prepared
                .admit(
                    &batch,
                    &batch,
                    0,
                    &self.input.ticket.source.as_ref().unwrap().target,
                    &self.input.history,
                    &self.shared,
                )
                .await
                .unwrap();
            let pending = reactions::capture_intake_pending(
                &self.shared,
                target.channel_id,
                target.message_id,
                "native_b2b_fixture",
            )
            .await
            .unwrap();
            let pending = serde_json::to_value(pending).unwrap();
            let episode = work
                .evidence_for_test()
                .ticket
                .owning_episode
                .as_ref()
                .unwrap();
            assert_eq!(pending["owner_generation"], json!(episode.generation));
            assert_eq!(episode.generation, self.shared.restart.current_generation);
            assert_eq!(pending["start_attempt"], json!(start.attempt().unwrap()));
            work
        }

        async fn submit(&self, work: NativeCleanup) {
            assert!(
                b2b_submit(&self.shared, work, &self.input.history)
                    .await
                    .unwrap()
            );
            let saved = self
                .input
                .history
                .try_native_settlement(NS, &self.input.ticket)
                .unwrap();
            assert!(saved.cleanup_complete);
            assert!(
                inflight::load_inflight_state_read_only(
                    &ProviderKind::Claude,
                    self.input.ticket.channel_id
                )
                .is_none()
            );
        }

        async fn post(&self, opener: u64, fail_last: bool) -> Vec<String> {
            let source = self.input.ticket.source.as_ref().unwrap();
            let source_id = source_id_for(&source.session_id, &source.transcript).unwrap();
            let mut capture = SourceCapture::open(source_id.clone(), opener).unwrap();
            let channel = self.input.ticket.channel_id;
            let spec = Initialized {
                policy_parent: None,
                channel,
                sources: vec![InitSource {
                    source_id,
                    delivery_start: opener,
                    prefix_hash: capture.prefix_hash(),
                }],
                initial_anchor: 0,
                build_digest: "native-b2b".into(),
                at: chrono::Utc::now(),
            };
            let store =
                OStore::open_if_enabled(&StoreConfig { enabled: true }, self.runtime.path())
                    .unwrap()
                    .unwrap();
            store.init_fixture_channel(&spec).unwrap();
            store
                .begin_fixture_era(&[channel], chrono::Utc::now(), |_| Ok(spec.clone()))
                .unwrap();
            let era = store.read_era().unwrap().unwrap();
            let mut output = store.open_channel(&era, channel).unwrap().unwrap();
            let mut derive = UnitDeriver::new(channel, ShadowProvider::Claude);
            let mut pieces = Vec::new();
            let end = fs::metadata(&source.transcript).unwrap().len();
            while capture.captured_through() < end {
                let CaptureOutcome::Batch(batch) = capture.poll(16 * 1024 * 1024) else {
                    panic!("O did not capture the b2b transcript");
                };
                output.append_spool(&batch, &capture.prefix_hash()).unwrap();
                pieces.extend(batch.records.iter().flat_map(|row| derive.derive(row)).filter(
                    |derived| matches!(derived, Derived::Piece(piece) if piece.unit_key.kind == UnitKind::Body)
                ));
            }
            let gate = Arc::new(OwnershipGate::default());
            gate.acquired();
            let port = Arc::new(GatewayPort::new(self.http.clone(), BOT_ID));
            let alarms = Alarms::default();
            let mut writer = ChannelWriter::new(output, gate, port, Lease, alarms.clone());
            let mut posted = Vec::new();
            for (index, derived) in pieces.iter().enumerate() {
                let Derived::Piece(piece) = derived else {
                    unreachable!()
                };
                let fail = fail_last && index + 1 == pieces.len();
                self.discord.refuse_message_writes(fail);
                let step = Box::pin(writer.deliver(derived)).await;
                if fail {
                    assert_eq!(step, Step::Stopped);
                    assert!(self.discord.refused_texts().contains(&piece.payload));
                } else {
                    assert_eq!(step, Step::Done);
                    posted.push(piece.payload.clone());
                }
            }
            self.discord.refuse_message_writes(false);
            // The refusal injected above is the only alarm a writer may raise here.
            let refusal = [(channel, WriterAlarm::Blocked { status: 403 })];
            assert_eq!(*alarms.0.lock().unwrap(), refusal[..usize::from(fail_last)]);
            posted
        }

        async fn tick(&self, shared: &Arc<SharedData>) {
            let _rest = crate::services::discord::rest_for_test(self.http.clone());
            Box::pin(run_first_tick_for_test(&self.http, shared)).await;
        }

        fn marks(&self, shared: &SharedData, mark: char) -> usize {
            shared
                .turn_view_reconciler
                .ops()
                .iter()
                .filter(|op| op.target == self.target() && op.add && op.emoji == mark)
                .count()
        }

        fn assert_mark(&self, shared: &SharedData, mark: char) {
            assert_eq!(
                (self.marks(shared, '✅'), self.marks(shared, '⚠')),
                if mark == '✅' { (1, 0) } else { (0, 1) }
            );
            assert!(matches!(
                self.work().state,
                store::State::Done {
                    outcome: reactions::TurnViewTerminalOutcome::Applied,
                    ..
                }
            ));
        }
    }

    impl Drop for Lane {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    async fn settles(large: bool, before: &[Value], rows: &[Value], body: &[&str], mark: char) {
        let lane = Lane::new().await;
        let opener = lane.transcript(large, before, rows);
        for (row, message) in rows.iter().zip(lane.input.ticket.channel_id + 2..) {
            if row["message"]["content"].is_string() {
                lane.follower(row, message);
            }
        }
        let work = lane.admit(opener).await;
        assert_eq!(work.evidence_for_test().disposition, Disposition::Executed);
        assert_eq!(work.evidence_for_test().run.as_ref().unwrap().start, opener);
        lane.submit(work).await;
        assert_eq!(lane.marks(&lane.shared, '✅'), 0);
        assert_eq!(lane.post(opener, false).await, body);
        lane.tick(&lane.shared).await;
        lane.assert_mark(&lane.shared, mark);
    }

    #[tokio::test]
    async fn native_reaction_b2b_two_followers() {
        Box::pin(settles(
            false,
            &[],
            &[
                answer("primary body"),
                user("first", "joined one"),
                answer("first follower body"),
                user("second", "joined two"),
                answer("second follower body"),
                result(false),
            ],
            &[
                "primary body",
                "first follower body",
                "second follower body",
            ],
            '✅',
        ))
        .await;
    }

    #[tokio::test]
    async fn native_reaction_b2b_tool_only() {
        Box::pin(settles(false, &[], &[
            json!({"type":"assistant","uuid":"tool","sessionId":"native",
                "apiBlockIndex":0,"message":{"id":"tool","role":"assistant","content":[{"type":"tool_use","id":"tool1","name":"Read","input":{}}]}}),
            json!({"type":"user","uuid":"tool-result","sessionId":"native",
                "message":{"content":[{"type":"tool_result","tool_use_id":"tool1","content":"read"}]}}),
            result(false),
        ], &[], '✅')).await;
    }

    #[tokio::test]
    async fn native_reaction_b2b_is_error() {
        Box::pin(settles(
            false,
            &[],
            &[answer("body before error"), result(true)],
            &["body before error"],
            '⚠',
        ))
        .await;
    }

    #[tokio::test]
    async fn native_reaction_b2b_source_beyond_prefix_cap() {
        Box::pin(settles(
            true,
            &[],
            &[answer("body in large session"), result(false)],
            &["body in large session"],
            '✅',
        ))
        .await;
    }

    #[tokio::test]
    async fn native_reaction_b2b_body_after_stop_hook() {
        let lane = Lane::new().await;
        let opener = lane.transcript(
            false,
            &[],
            &[
                answer("in-range body"),
                json!({"type":"system","subtype":"stop_hook_summary","sessionId":"native"}),
                answer("late body after the settled closer"),
                result(false),
            ],
        );
        let work = lane.admit(opener).await;
        assert!(
            work.evidence_for_test().range.1
                < fs::metadata(&lane.input.ticket.source.as_ref().unwrap().transcript)
                    .unwrap()
                    .len()
        );
        lane.submit(work).await;
        assert_eq!(lane.post(opener, true).await, ["in-range body"]);
        lane.tick(&lane.shared).await;
        lane.assert_mark(&lane.shared, '✅');
    }

    #[tokio::test]
    async fn native_reaction_b2b_last_piece_refused_leaves_owed() {
        let lane = Lane::new().await;
        let opener = lane.transcript(
            false,
            &[],
            &[answer("first"), answer("refused"), result(false)],
        );
        let work = lane.admit(opener).await;
        lane.submit(work).await;
        assert_eq!(lane.post(opener, true).await, ["first"]);
        lane.tick(&lane.shared).await;
        assert_eq!(lane.work().state, store::State::Owed);
        assert!(
            lane.work().attempts > 0,
            "the tick attempted to prove the run"
        );
        assert_eq!(lane.marks(&lane.shared, '✅'), 0);
    }

    #[tokio::test]
    async fn native_reaction_b2b_posted_work_survives_two_restarts() {
        let lane = Lane::new().await;
        let opener = lane.transcript(false, &[], &[answer("durable body"), result(false)]);
        let work = lane.admit(opener).await;
        lane.submit(work).await;
        assert_eq!(lane.post(opener, false).await, ["durable body"]);
        assert_eq!(lane.work().state, store::State::Owed);
        assert_eq!(lane.marks(&lane.shared, '✅'), 0);
        let restarted = b2b_shared(None);
        lane.tick(&restarted).await;
        lane.assert_mark(&restarted, '✅');
        let restarted_again = b2b_shared(None);
        lane.tick(&restarted_again).await;
        assert_eq!(lane.marks(&restarted_again, '✅'), 0);
        assert_eq!(
            lane.discord
                .post_count(lane.input.ticket.channel_id, "durable body"),
            1
        );
    }

    #[tokio::test]
    async fn native_reaction_b2b_recovers_failed_capture() {
        let lane = Lane::new().await;
        let blocked = lane.runtime.path().join("runtime/discord_native_reactions");
        fs::write(&blocked, "unwritable work directory").unwrap();
        let opener = lane.transcript(false, &[], &[answer("recover me"), result(false)]);
        let work = lane.admit(opener).await;
        let watcher_pin = work.row_for_test().clone();
        lane.submit(work).await;
        fs::remove_file(blocked).unwrap();
        assert!(!lane.work_path().exists());
        path_b_complete_for_test(
            &lane.shared,
            &lane.http,
            lane.target().channel_id,
            &watcher_pin,
        )
        .await;
        assert_eq!(
            lane.marks(&lane.shared, '✅'),
            0,
            "the registry still holds custody"
        );
        assert_eq!(lane.post(opener, false).await, ["recover me"]);
        let restarted = b2b_shared(None);
        lane.tick(&restarted).await;
        lane.assert_mark(&restarted, '✅');
        assert!(lane.work().recovered);
    }

    #[tokio::test]
    async fn native_reaction_b2b_clear_stays_cleared() {
        let lane = Lane::new().await;
        let opener = lane.transcript(false, &[], &[answer("answer before clear"), result(false)]);
        let work = lane.admit(opener).await;
        lane.submit(work).await;
        assert_eq!(lane.post(opener, false).await, ["answer before clear"]);
        let target = lane.target();
        assert!(
            reactions::note_intake_turn_cleared(
                &lane.shared,
                &lane.http,
                target.channel_id,
                target.message_id,
                1,
                "native_b2b_watchdog"
            )
            .await
        );
        let restarted = b2b_shared(None);
        lane.tick(&restarted).await;
        assert_eq!(lane.marks(&restarted, '✅'), 0);
        assert!(matches!(
            lane.work().state,
            store::State::Done {
                outcome: reactions::TurnViewTerminalOutcome::Absent,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn native_reaction_b2b_cancelled_has_no_reaction_work() {
        let lane = Lane::new().await;
        // Claude's typed interrupted prompt is a strict cancelled closer.
        let opener = lane.transcript(
            false,
            &[],
            &[json!({"type":"user","uuid":"cancel","sessionId":"native",
            "message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]}})],
        );
        let work = lane.admit(opener).await;
        assert_eq!(work.evidence_for_test().disposition, Disposition::Cancelled);
        let watcher_pin = work.row_for_test().clone();
        lane.submit(work).await;
        path_b_complete_for_test(
            &lane.shared,
            &lane.http,
            lane.target().channel_id,
            &watcher_pin,
        )
        .await;
        lane.tick(&lane.shared).await;
        assert!(!lane.work_path().exists());
        assert_eq!(lane.marks(&lane.shared, '✅'), 0);
        assert_eq!(lane.marks(&lane.shared, '⚠'), 0);
    }

    #[tokio::test]
    async fn native_reaction_b2b_legacy_projection_cannot_consume_work() {
        let lane = Lane::new().await;
        let opener = lane.transcript(false, &[], &[answer("rollback body"), result(false)]);
        let mut work = lane.admit(opener).await;
        let row = work.row_mut_for_test();
        row.user_text = "한국어 원본 입력".into();
        row.turn_start_offset = Some(opener);
        row.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
        inflight::save_inflight_state(row).unwrap();
        let row = row.clone();
        assert_eq!(lane.post(opener, false).await, ["rollback body"]);
        let legacy_file = lane.runtime.path().join(format!(
            "runtime/discord_pending_o_deliveries/claude/{}.json",
            row.channel_id
        ));
        let _rest = crate::services::discord::rest_for_test(lane.http.clone());
        let _route = crate::services::tui_o::cutover::test_override::force_channels(&[(
            row.channel_id,
            row.runtime_kind.unwrap(),
        )]);
        lane.submit(work).await;
        o_pending::capture(&ProviderKind::Claude, &row).await;
        assert!(
            legacy_file.is_file(),
            "rollback sees a real legacy pending entry"
        );
        o_pending::project(&lane.shared, &ProviderKind::Claude, row.channel_id).await;
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&legacy_file).unwrap()).unwrap(),
            json!([])
        );
        assert_eq!(lane.work().state, store::State::Owed);
        let restarted = b2b_shared(None);
        lane.tick(&restarted).await;
        lane.assert_mark(&restarted, '✅');
        assert_eq!(lane.discord.post_count(row.channel_id, "rollback body"), 1);
    }

    #[tokio::test]
    async fn native_reaction_b2b_path_b_before_post() {
        for is_error in [false, true] {
            let lane = Lane::new().await;
            let opener = lane.transcript(false, &[], &[answer("owned body"), result(is_error)]);
            let work = lane.admit(opener).await;
            let watcher_pin = work.row_for_test().clone();
            lane.submit(work).await;
            path_b_complete_for_test(
                &lane.shared,
                &lane.http,
                lane.target().channel_id,
                &watcher_pin,
            )
            .await;
            assert_eq!(
                lane.marks(&lane.shared, '✅'),
                0,
                "Path B ran before O posted"
            );
            assert_eq!(lane.marks(&lane.shared, '⚠'), 0);
            assert!(lane.discord.delivered_texts().is_empty());
            assert_eq!(lane.post(opener, false).await, ["owned body"]);
            lane.tick(&lane.shared).await;
            lane.assert_mark(&lane.shared, if is_error { '⚠' } else { '✅' });
        }
    }

    #[tokio::test]
    async fn native_reaction_b2b_path_b_preserves_non_native_marks() {
        use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
        for (provider, runtime, selected) in [
            (ProviderKind::Claude, Some(ClaudeTui), true),
            (ProviderKind::Codex, Some(CodexTui), true),
            (ProviderKind::Claude, None, false),
        ] {
            let lane = Lane::new().await;
            let target = lane.target();
            assert!(
                reactions::note_intake_turn_started(
                    &lane.shared,
                    &lane.http,
                    target.channel_id,
                    target.message_id,
                    1,
                    "intake_start"
                )
                .await
            );
            let mut row = b2b_row(&lane.input);
            row.provider = provider.as_str().into();
            row.runtime_kind = runtime;
            let channels = if selected {
                vec![(row.channel_id, runtime.unwrap())]
            } else {
                Vec::new()
            };
            let _routing =
                crate::services::tui_o::cutover::test_override::force_channels(&channels);
            path_b_complete_for_test(&lane.shared, &lane.http, target.channel_id, &row).await;
            assert_eq!(
                lane.marks(&lane.shared, '✅'),
                1,
                "{provider:?} {runtime:?}"
            );
        }
    }

    #[tokio::test]
    async fn native_reaction_b2b_restart_report_preserves_its_own_marks() {
        for (native, state, delivery_refused, expected_done) in [
            (true, RestartReportState::Succeeded, false, 0),
            (
                true,
                RestartReportState::Failed(RestartFailure::Unverified),
                false,
                0,
            ),
            (false, RestartReportState::Succeeded, false, 1),
            (
                false,
                RestartReportState::Failed(RestartFailure::RolledBack),
                false,
                1,
            ),
            (
                false,
                RestartReportState::Failed(RestartFailure::Unverified),
                true,
                0,
            ),
        ] {
            let lane = Lane::new().await;
            let target = lane.target();
            lane.discord.name_channel(target.channel_id.get(), "adk-cc");
            if native {
                let opener =
                    lane.transcript(false, &[], &[answer("unposted native body"), result(false)]);
                let work = lane.admit(opener).await;
                lane.submit(work).await;
            } else {
                assert!(
                    reactions::note_intake_turn_started(
                        &lane.shared,
                        &lane.http,
                        target.channel_id,
                        target.message_id,
                        1,
                        "explicit_restart"
                    )
                    .await
                );
            }
            let provider = ProviderKind::Claude;
            let path = restart_report::restart_report_path(
                &lane.runtime.path().join("runtime/discord_restart_reports"),
                &provider,
                target.channel_id.get(),
            );
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(
                &path,
                json!({
                    "version": 2, "provider": "claude", "channel_id": target.channel_id.get(),
                    "attempt": RestartAttempt::new(), "state": state,
                    "created_at": chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                    "channel_name": "adk-cc", "user_msg_id": target.message_id.get(), "generation": 1,
                })
                .to_string(),
            )
            .unwrap();
            lane.discord.refuse_message_writes(delivery_refused);
            Box::pin(restart_report::flush_restart_reports(
                &lane.http,
                &lane.shared,
                &provider,
            ))
            .await;
            if delivery_refused {
                assert_eq!(
                    lane.discord.refused_texts().len(),
                    1,
                    "the report attempted a POST"
                );
            } else {
                assert_eq!(
                    lane.discord.delivered_texts().len(),
                    1,
                    "the report was posted"
                );
                assert!(!path.exists(), "the accepted report was consumed");
            }
            assert_eq!(
                lane.marks(&lane.shared, '✅'),
                expected_done,
                "{native} {state:?}"
            );
        }
    }
}
