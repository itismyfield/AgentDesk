use crate::services::discord::turn_finalizer::{
    CompletionAdmissionPlan, FinalizeContext, FinalizeOutcome, TerminalEvent, TurnKey,
    actor_state::LedgerEntry,
    terminal_handler::{NativeCleanup, NativePrepared},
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
use crate::services::tui_o::writer::input_facts::native::Observation;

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
    let mut facts =
        crate::services::tui_o::writer::input_facts::InputFacts::open(binding.clone()).unwrap();
    facts.observe_native().unwrap();
    facts.poll(u64::MAX).unwrap();
    Observation {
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
    use crate::db::test_postgres_db::TestPostgresDb;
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

#[tokio::test]
async fn native_8148_b2b2_runtime_witness_rejects_nonce_aba_under_row_lock() {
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
    let (outcome, reason) =
        b2b_shared(None).retire_native_row(&ProviderKind::Claude, &captured, false);
    assert_eq!(outcome, inflight::GuardedClearOutcome::UserMsgMismatch);
    assert_eq!(reason, "native_runtime_changed");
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
            f.ticket.key["identity"]["primary"].as_u64().unwrap(),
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
async fn native_8148_s2_blocked_pg_does_not_hold_finalizer_actor() {
    use crate::db::test_postgres_db::TestPostgresDb;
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
    let channel = if kind == "cancel" { 81489701 } else { 81489703 };
    let f = Fixture::at(
        runtime.path().join(format!("runtime/{kind}.json")),
        channel,
        true,
    );
    let shared = b2b_shared(None);
    let (key, actor) = b2b_active(&f, &shared).await;
    let mut row = b2b_row(&f);
    row.current_msg_id = key.channel_id.get() + 50;
    crate::services::discord::inflight::save_inflight_state(&row).unwrap();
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
        "cancel" => {
            let result = await_within(
                shared.turn_finalizer.submit_terminal(
                    key,
                    ProviderKind::Claude,
                    TerminalEvent::Cancel,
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
    assert!(
        crate::services::discord::status_panel_orphan_store::is_queued(
            &ProviderKind::Claude,
            &shared.token_hash,
            row.channel_id,
            row.current_msg_id,
        )
    );
    assert_eq!(
        shared
            .restart
            .global_active
            .load(std::sync::atomic::Ordering::SeqCst),
        if kind == "clear" { 1 } else { 0 }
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
    for control in ["cancel", "clear"] {
        control_case(control).await;
    }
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
                    crate::services::discord::turn_finalizer::CompletionAdmissionPlan::Immediate,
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
            lock.try_lock().expect("fixture must own the history lock");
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
        assert!(
            await_within(shared.turn_finalizer.native_scope(key, &actor), WAIT_CAP)
                .await
                .unwrap(),
            "the finalizer must answer while the fixture still holds the history lock"
        );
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
    use crate::db::test_postgres_db::TestPostgresDb;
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
        let start =
            |owner| crate::services::discord::turn_finalizer::actor_state::FinalizeMsg::Start {
                key,
                provider: ProviderKind::Claude,
                relay_owner: owner,
                recovery_lease: None,
                completion_admission_plan:
                    crate::services::discord::turn_finalizer::CompletionAdmissionPlan::Immediate,
                shared: Arc::downgrade(&shared),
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
                    initial_binding_seq: None,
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
        let port = crate::services::discord::turn_finalizer::terminal_handler::native_supply::port(
            self.writer.channel(),
            shared.clone(),
            self.bindings.clone(),
        );
        self.poll_with(&port).await;
    }
    async fn poll_with(
        &mut self,
        port: &crate::services::tui_o::writer::actor::native_input::NativePort,
    ) {
        self.sources.follow(&mut self.writer).unwrap();
        self.sources
            .capture(&mut self.writer, &mut self.deriver, &mut self.owed)
            .unwrap();
        self.sources.tend(&mut self.writer).unwrap();
        self.sources.offer_native(port).await;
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
async fn native_8148_supply_withdraw_reaches_native_actor_row_and_next_head_pg() {
    use crate::db::test_postgres_db::TestPostgresDb;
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
    use crate::db::test_postgres_db::TestPostgresDb;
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
    use crate::db::test_postgres_db::TestPostgresDb;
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
                use crate::services::discord::turn_finalizer::operator_release;
                let expected =
                    operator_release::identity(&shared, &ProviderKind::Claude, key.channel_id)
                        .await
                        .unwrap()
                        .unwrap();
                let result = await_within(
                    operator_release::release_on(
                        &shared,
                        &ProviderKind::Claude,
                        key.channel_id,
                        operator_release::ReleaseRequest {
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
    use crate::db::test_postgres_db::TestPostgresDb;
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
async fn native_8148_receipt_busy_followers_without_manual_event_pg() {
    use crate::db::test_postgres_db::TestPostgresDb;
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
    use crate::db::test_postgres_db::TestPostgresDb;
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
async fn native_8148_resume_coexisting_boot_and_live_use_their_own_bindings_pg() {
    use crate::db::test_postgres_db::TestPostgresDb;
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

fn frame_on_source(
    f: &Fixture,
    message: u64,
    offset: usize,
    body: &str,
    target: serde_json::Value,
) -> Fixture {
    use serde_json::json;
    let mut input = f.input.clone();
    input["identity"]["primary"] = json!(message);
    input["identity"]["sources"][0]["message_id"] = json!(message);
    input["attempt"]["nonce"] = json!(format!("attempt-{message}"));
    input["attempt"]["source"]["offset"] = json!(offset);
    input["attempt"]["target"] = target;
    input["payload"]["frame"] = json!(body);
    let ns = "native-fixture";
    f.history.prepare(ns, &input).unwrap();
    let mut ticket = f.ticket.clone();
    ticket.key = json!({"identity":input["identity"],"attempt":input["attempt"]});
    ticket.source = Some(f.history.source(ns, &ticket.key).unwrap());
    ticket.owning_episode = Some(
        crate::services::tui_input::human_frame::history::v2::native::Episode {
            user_message_id: message,
            turn_nonce: format!("episode-{}-{message}", ticket.channel_id),
            generation: 1,
            extra: Default::default(),
        },
    );
    f.history.prepare_native(ns, &ticket).unwrap();
    Fixture {
        history: f.history.clone(),
        ticket,
        input,
    }
}

fn contest_frame(f: &Fixture) {
    let mut sibling = f.input.clone();
    sibling["attempt"]["nonce"] = serde_json::json!("not-sent");
    let ns = "native-fixture";
    f.history.prepare(ns, &sibling).unwrap();
    let mut refused = f.ticket.clone();
    refused.key["attempt"] = sibling["attempt"].clone();
    f.history.prepare_native(ns, &refused).unwrap();
    f.history.native_not_sent_blocking(ns, &refused).unwrap();
    sibling["attempt"]["nonce"] = serde_json::json!("unconfirmed");
    f.history.prepare(ns, &sibling).unwrap();
    f.history.note_native_any_key(ns, &f.ticket).unwrap();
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
    use crate::db::test_postgres_db::TestPostgresDb;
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
    let stale = frame_on_source(
        &f,
        f.ticket.channel_id + 100,
        0,
        "stale input",
        source.target.clone(),
    );
    contest_frame(&stale);
    let stale_user = serde_json::json!({"type":"user","uuid":"stale","sessionId":"native","message":{"content":"stale input"}});
    let duration = serde_json::json!({"type":"system","subtype":"turn_duration"});
    let all = format!("{stale_user}\n{duration}\n{all}");
    let lines: Vec<_> = all.lines().collect();
    std::fs::write(
        &source.transcript,
        lines[..lines.len() - 1].join("\n") + "\n",
    )
    .unwrap();
    let shared = b2b_shared(Some(pool.clone()));
    let (key, actor) = b2b_active(&f, &shared).await;
    let mut row = b2b_row(&f);
    row.current_msg_id = key.channel_id.get() + 50;
    crate::services::discord::inflight::save_inflight_state(&row).unwrap();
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
    let port = memo_port::port_for(&f, &shared, &capture);
    capture.poll_with(&port).await;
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
    capture.poll_with(&port).await;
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
        crate::services::discord::status_panel_orphan_store::is_queued(
            &ProviderKind::Claude,
            &shared.token_hash,
            row.channel_id,
            row.current_msg_id,
        )
    );
    assert!(
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .outcome
            .is_none()
    );
    capture.poll_with(&port).await;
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
    use crate::db::test_postgres_db::TestPostgresDb;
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
    let mut row = b2b_row(&f);
    row.current_msg_id = key.channel_id.get() + 50;
    crate::services::discord::inflight::save_inflight_state(&row).unwrap();
    let queued = || {
        crate::services::discord::status_panel_orphan_store::is_queued(
            &ProviderKind::Claude,
            &shared.token_hash,
            row.channel_id,
            row.current_msg_id,
        )
    };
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
    assert!(!queued());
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
    assert!(queued());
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
async fn native_8148_barrier_rebound_epoch_preserves_replacement_pg() {
    for stale_binding in [false, true] {
        barrier_epoch_case(stale_binding).await;
    }
}

async fn barrier_epoch_case(stale_binding: bool) {
    use crate::db::test_postgres_db::TestPostgresDb;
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
    use crate::db::test_postgres_db::TestPostgresDb;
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
    use crate::db::test_postgres_db::TestPostgresDb;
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
                    .ticket
                    .clone();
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
    for existing_receipt in [false, true] {
        assert_one_outcome_from_actual_o_capture(existing_receipt).await;
    }
}

async fn assert_one_outcome_from_actual_o_capture(existing_receipt: bool) {
    use crate::db::test_postgres_db::TestPostgresDb;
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
    if existing_receipt {
        let s = f.ticket.source.as_ref().unwrap();
        assert_eq!(
            f.history.receipt(
                "native-fixture",
                &f.ticket.key,
                (&s.transcript, 0, "user", Some("own"), "한국어 원본 입력")
            ),
            Some(true)
        );
    }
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
async fn native_8148_receipt_visible_unconfirmed_barrier_pg() {
    for (strict, boot) in [(false, false), (true, true)] {
        receipt_visible_unconfirmed(strict, boot).await;
    }
}
async fn receipt_visible_unconfirmed(strict: bool, boot: bool) {
    use crate::db::test_postgres_db::TestPostgresDb;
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

mod native_closed_lease {
    use super::*;
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::{
        inflight,
        turn_finalizer::{
            native_prepare::{BootInputs, boot_ready},
            test_support::{replay_closed_proof, restore_with_locked_receipt, take_native_orphans},
        },
    };
    use serde_json::json;
    use std::sync::atomic::Ordering;

    fn advance_closed_placeholder(channel: u64, message: u64) {
        let read =
            || inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel).unwrap();
        let mut row = read();
        row.current_msg_id = message;
        inflight::save_inflight_state(&row).unwrap();
        assert!(read().save_generation > row.save_generation);
    }

    #[tokio::test]
    async fn closed_episode_live_retry_acks_once_after_receipt_row_clear_refusal_pg() {
        use crate::services::discord::turn_completion_events;
        use crate::services::discord::turn_finalizer::{
            actor_state::Phase, terminal_handler::native_policy,
        };
        use crate::services::turn_orchestrator::{QueuePersistenceContext, ReleaseCommit};
        use adk_test_support::test_support::wait::{WAIT_CAP, poll_within};

        let runtime = crate::config::TestRuntimeRootGuard::new();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared = b2b_shared(Some(pool.clone()));
        let namespace = format!("claude/{}", shared.token_hash);
        let channel = 9_284_050;
        let placeholder = channel + 10;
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
        row.current_msg_id = placeholder;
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
            Some((source.offset, true))
        );
        let proof = json!({"row": row, "file": source.file, "start": source.offset,
            "end": std::fs::metadata(&source.transcript).unwrap().len()});
        let stale_boot = BootInputs::prepare(&runtime.path().join("runtime"), 2).unwrap();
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
        let persistence =
            QueuePersistenceContext::new(&ProviderKind::Claude, &shared.token_hash, None);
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
                    released: Box::new(|| {
                        panic!("a mismatched custody must not release the actor")
                    }),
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
                        move || {
                            history.try_prove_closed_episode(&namespace, &ticket, &proof, revision)
                        }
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
                assert!(take_native_orphans(&shared).is_empty());
                std::fs::remove_dir(&lock_path).unwrap();
                advance_closed_placeholder(channel, placeholder);
            }
        }
        assert_eq!(take_native_orphans(&shared), [(channel, placeholder)]);
        assert!(events.try_recv().unwrap().queue_is_eligible());
        native_policy::reconcile(&mut entry, &shared).await;
        assert!(events.try_recv().is_err());
        assert!(take_native_orphans(&shared).is_empty());

        let mut restarted = b2b_shared(Some(pool.clone()));
        Arc::get_mut(&mut restarted)
            .unwrap()
            .restart
            .current_generation = 2;
        stale_boot.restore(&restarted).await.unwrap();
        assert!(boot_ready(&restarted, key.channel_id).await);
        assert!(take_native_orphans(&restarted).is_empty());
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn native_placeholder_defers_to_legacy_but_missing_binding_stays_unproved() {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let f = Fixture::at(
            runtime.path().join("runtime/injected_frames.json"),
            9_284_056,
            true,
        );
        let shared = b2b_shared(None);
        let (key, actor) = b2b_active(&f, &shared).await;
        let mut row = b2b_row(&f);
        supply_register(&f, &shared, key, Some(actor)).await;
        row.runtime_kind = Some(row.runtime_kind_for_recovery());
        row.session_key = Some("unbound-native-session".into());
        row.herdr_turn_start = Some(
            serde_json::from_value(json!({
                "turn_nonce":row.turn_nonce, "execution_nonce":row.hosted_execution_nonce,
                "source":row.output_path, "offset":0, "file":f.ticket.source.as_ref().unwrap().file
            }))
            .unwrap(),
        );
        let collect = async || {
            shared
                .collect_closed_episode_proof(&ProviderKind::Claude, key.channel_id)
                .await
        };
        inflight::save_inflight_state(&row).unwrap();
        assert!(collect().await.is_err());
        row.long_running_placeholder_active = true;
        inflight::save_inflight_state(&row).unwrap();
        assert!(matches!(collect().await, Ok(None)));
    }

    fn proved_input(
        root: &std::path::Path,
        channel: u64,
        namespace: &str,
    ) -> (Fixture, inflight::InflightTurnState, serde_json::Value) {
        let f = Fixture::at_namespace(
            root.join("injected_frames.json"),
            channel,
            channel + 1,
            true,
            json!({"host":"herdr","owner":"fixture-pane","execution_nonce":"incarnation-1"}),
            namespace,
        );
        let row = b2b_row(&f);
        let source = f.ticket.source.as_ref().unwrap();
        let proof = json!({"row":row,"file":source.file,"start":source.offset,"end":std::fs::metadata(&source.transcript).unwrap().len()});
        f.history.note_native_any_key(namespace, &f.ticket).unwrap();
        let revision = f
            .history
            .native_classification_revision_for_channel(channel)
            .unwrap();
        f.history
            .try_prove_closed_episode(namespace, &f.ticket, &proof, revision)
            .unwrap();
        (f, row, proof)
    }

    #[tokio::test]
    async fn acked_boot_input_is_ready_after_sibling_history_busy_pg() {
        use crate::services::discord::turn_finalizer::terminal_handler::native_supply::native_completion::hook_tests::HOLD_SETTLEMENT_LOCK;
        use adk_test_support::test_support::wait::{WAIT_CAP, poll_within};

        let runtime = crate::config::TestRuntimeRootGuard::new();
        let root = runtime.path().join("runtime");
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let mut shared = b2b_shared(Some(pool.clone()));
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = 2;
        let namespace = format!("claude/{}", shared.token_hash);
        let channel = 9_284_052;
        let (a, _, _) = proved_input(&root, channel, &namespace);
        let b = Fixture::at_namespace(
            root.join("injected_frames.json"),
            channel + 2,
            channel + 3,
            true,
            json!({"host":"herdr","owner":"fixture-pane","execution_nonce":"incarnation-2"}),
            &namespace,
        );
        b.history
            .note_native_any_key(&namespace, &b.ticket)
            .unwrap();
        let first = BootInputs::prepare(&root, 2).unwrap();
        let lock = std::fs::File::options()
            .read(true)
            .write(true)
            .open(root.join("injected_frames.lock"))
            .unwrap();
        let error = HOLD_SETTLEMENT_LOCK
            .scope(lock, first.restore(&shared))
            .await
            .unwrap_err();
        assert_eq!(error, "native control history busy");
        assert!(
            a.history
                .native_settlement(&namespace, &a.ticket)
                .unwrap()
                .closed_episode_acked()
        );
        BootInputs::prepare(&root, 2)
            .unwrap()
            .restore(&shared)
            .await
            .unwrap();
        poll_within(
            async || {
                boot_ready(&shared, ChannelId::new(channel))
                    .await
                    .then_some(())
                    .ok_or_else(|| "acked channel held".into())
            },
            WAIT_CAP,
            "closed input after partial native boot restore",
        )
        .await
        .unwrap();
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn proved_before_crash_resumes_without_an_actor_and_reopening_acked_input_pg() {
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
        let root = runtime.path().join("runtime");
        let (f, row, proof) = proved_input(&root, channel, &namespace);
        assert!(
            f.history
                .native_classification_for_channel(channel)
                .unwrap()
                .has_open_barrier
        );
        let placeholder = channel + 10;
        advance_closed_placeholder(channel, placeholder);
        let id = ChannelId::new(channel);
        restore_with_locked_receipt(&shared, BootInputs::prepare(&root, 2).unwrap(), &row).await;
        let settlement = f.history.native_settlement(&namespace, &f.ticket).unwrap();
        assert!(settlement.closed_episode_acked() && settlement.outcome.is_none());
        assert!(boot_ready(&shared, id).await);
        assert!(inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel).is_none());
        assert_eq!(take_native_orphans(&shared), [(channel, placeholder)]);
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
        let mut successor = row;
        successor.user_msg_id += 1;
        successor.current_msg_id = successor.user_msg_id;
        successor.finalizer_turn_id = successor.user_msg_id;
        successor.turn_nonce = Some("successor".into());
        successor.born_generation = 3;
        inflight::save_inflight_state(&successor).unwrap();
        assert_eq!(
            replay_closed_proof(&next, &f, &namespace, &proof).await,
            Ok(false)
        );
        let retained =
            inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel).unwrap();
        assert_eq!(retained.turn_nonce, successor.turn_nonce);
        assert!(take_native_orphans(&next).is_empty());
        pool.close().await;
        db.drop().await;
    }
}

#[path = "native_memo_port_tests.rs"]
mod memo_port;

mod native_redesign_red {
    use super::*;
    use crate::services::discord::runtime_store::durable_publish::flush_probe::{
        Gate, Plan, Step, Watch,
    };
    use crate::services::discord::turn_finalizer::native_prepare::{self, Handle};
    use crate::services::tui_input::human_frame::history::v2::Registry;
    use crate::services::tui_input::human_frame::history::v2::native_delivery::{
        Delivered, boot_custody_records,
    };
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within, poll_within};
    use serde_json::{Value, json};
    use std::path::{Path, PathBuf};

    const NS: &str = "native-fixture";
    const FRAME: &str = "한국어 원본 입력";
    const PASSIVE: usize = 6_816;

    struct ReleasePublish(Arc<Gate>);

    impl Drop for ReleasePublish {
        fn drop(&mut self) {
            self.0.release();
        }
    }

    fn file_id(path: &Path) -> [u64; 2] {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path).unwrap();
        [meta.dev(), meta.ino()]
    }

    fn attempt_input(dir: &Path, channel: u64, message: u64, execution: &str) -> Value {
        let transcript = dir.join(format!("{channel}-{message}-{execution}.jsonl"));
        if !transcript.exists() {
            std::fs::write(&transcript, "native input\n").unwrap();
        }
        json!({"identity":{"primary":message,"sources":[{"message_id":message,"queued_generation":1}]},
            "attempt":{"nonce":format!("attempt-{channel}-{message}-{execution}"),"provider":"claude",
                "target":{"host":"herdr","owner":"fixture-pane","execution_nonce":execution},
                "source":{"kind":"existing","session_id":"native","transcript":transcript,
                    "file":file_id(&transcript),"offset":0}},
            "original":{"author_id":7},"payload":{"frame":FRAME}})
    }

    fn attempt(
        history: &Registry,
        dir: &Path,
        channel: u64,
        message: u64,
        execution: &str,
    ) -> Result<Fixture, String> {
        let input = attempt_input(dir, channel, message, execution);
        history.prepare(NS, &input)?;
        let key = json!({"identity":input["identity"],"attempt":input["attempt"]});
        let ticket = crate::services::tui_input::human_frame::history::v2::native::Ticket {
            key: key.clone(),
            channel_id: channel,
            source: Some(history.source(NS, &key)?),
            extra: Default::default(),
            owning_episode: Some(
                crate::services::tui_input::human_frame::history::v2::native::Episode {
                    user_message_id: message,
                    turn_nonce: format!("episode-{channel}-{message}"),
                    generation: 1,
                    extra: Default::default(),
                },
            ),
        };
        history.prepare_native(NS, &ticket)?;
        Ok(Fixture {
            history: history.clone(),
            ticket,
            input,
        })
    }

    fn settle(f: &Fixture) -> Result<(), String> {
        let transcript = &f.ticket.source.as_ref().unwrap().transcript;
        let row = format!("own-{}", f.ticket.channel_id);
        f.history
            .receipt(
                NS,
                &f.ticket.key,
                (transcript, 0, "user", Some(&row), FRAME),
            )
            .filter(|accepted| *accepted)
            .ok_or("receipt refused")?;
        f.history.note_native_any_key(NS, &f.ticket)?;
        let outcome = Fixture::outcome(Disposition::Executed);
        f.history.record_native_outcome(NS, &f.ticket, &outcome)?;
        f.history.ack_native_cleanup(NS, &f.ticket, &outcome)?;
        Ok(())
    }

    fn seed_passive(history: &Registry, path: &Path, dir: &Path, count: usize) {
        let input = attempt_input(dir, 1, 1, "seed");
        history.prepare("seed", &input).unwrap();
        history
            .project(
                &json!({"namespace":"seed","terminal_identities":[{"identity":input["identity"]}]}),
            )
            .unwrap();
        let snapshot = history.json().unwrap();
        let mut passive = snapshot["passive"].as_array().unwrap().clone();
        let template = passive
            .iter()
            .find(|p| p["registration"]["namespace"] == "seed")
            .unwrap()
            .clone();
        passive.extend((0..count).map(|i| {
            let mut copy = template.clone();
            let nonce = json!(format!("seed-{i}"));
            copy["registration"]["key"]["attempt"]["nonce"] = nonce.clone();
            copy["registration"]["key"]["identity"]["primary"] = json!(i);
            copy["entry"]["id"] = nonce;
            copy
        }));
        let raw = format!(
            "{{\"version\":{},\"live\":{},\"planned\":{},\"passive\":{}}}",
            snapshot["version"],
            snapshot["live"],
            snapshot["planned"],
            Value::Array(passive)
        );
        let staged = path.with_extension("seeded");
        std::fs::write(&staged, raw).unwrap();
        std::fs::rename(&staged, path).unwrap();
    }

    fn latch(path: &Path) -> (Arc<Gate>, Watch, ReleasePublish) {
        let gate = Arc::new(Gate::default());
        let watch = Watch::new(
            path,
            Plan {
                block: Some(gate.clone()),
                ..Plan::default()
            },
        );
        (gate.clone(), watch, ReleasePublish(gate))
    }

    async fn entered(gate: &Arc<Gate>) -> bool {
        let gate = gate.clone();
        await_within(
            tokio::task::spawn_blocking(move || gate.wait_entered(WAIT_CAP)),
            WAIT_CAP,
        )
        .await
        .unwrap()
    }

    fn published_bytes(watch: &Watch) -> usize {
        watch
            .events()
            .iter()
            .filter(|event| event.step == Step::ParentSync && event.ok)
            .map(|event| event.target_bytes.as_ref().map_or(0, String::len))
            .sum()
    }

    fn channel_batch(f: &Fixture) -> Observation {
        let mut batch = b2b_batch(f);
        let source = f.ticket.source.as_ref().unwrap();
        let scoped: Vec<_> = f
            .history
            .native_evidence_registrations_for_test()
            .unwrap()
            .into_iter()
            .filter(|r| {
                r.ticket.channel_id == f.ticket.channel_id
                    && r.ticket
                        .source
                        .as_ref()
                        .is_none_or(|s| s.transcript == source.transcript)
            })
            .collect();
        let mut facts =
            crate::services::tui_o::writer::input_facts::InputFacts::open(batch.binding.clone())
                .unwrap();
        facts.observe_native().unwrap();
        facts.poll(u64::MAX).unwrap();
        batch.registrations_fingerprint =
            crate::services::tui_o::writer::input_facts::native::registrations_fingerprint(&scoped)
                .unwrap();
        batch.evidence = facts.native_evidence(&scoped).unwrap();
        batch
    }

    type Probe = (String, tokio::task::JoinHandle<Result<(), String>>);

    fn blocking(name: &str, op: impl FnOnce() -> Result<(), String> + Send + 'static) -> Probe {
        (name.into(), tokio::task::spawn_blocking(op))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "native-redesign RED — GREEN at P6"]
    async fn r1_shared_history_publish_latch_of_one_channel_holds_no_other_channel() {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let dir = runtime.path().join("runtime");
        std::fs::create_dir_all(&dir).unwrap();
        let history = Registry::runtime().unwrap();
        let path = dir.join("injected_frames.json");
        let channel = |n: u64| 9_050_100 + n;
        let a = attempt(&history, &dir, channel(0), channel(0) + 1, "incarnation-1").unwrap();
        let d = attempt(&history, &dir, channel(3), channel(3) + 1, "incarnation-1").unwrap();
        let shared = b2b_shared(None);
        let (d_key, d_actor) = b2b_active(&d, &shared).await;
        b2b_row(&d);
        shared.turn_finalizer.register_start(
            d_key,
            ProviderKind::Claude,
            RelayOwnerKind::None,
            &shared,
        );
        let custody = await_within(
            Handle::prepare(
                &shared,
                d_key,
                Some(d_actor),
                history.clone(),
                NS.into(),
                d.ticket.clone(),
            ),
            WAIT_CAP,
        )
        .await
        .unwrap();
        history.note_native_any_key(NS, &d.ticket).unwrap();
        seed_passive(&history, &path, &dir, PASSIVE);

        let (gate, watch, release) = latch(&path);
        let latched = {
            let (history, ticket) = (history.clone(), a.ticket.clone());
            tokio::task::spawn_blocking(move || history.note_native_any_key(NS, &ticket))
        };
        assert!(
            entered(&gate).await,
            "A's publish never reached its fsync latch"
        );
        let follow = {
            let a_source = a.ticket.source.clone().unwrap();
            let (history, key) = (history.clone(), a.ticket.key.clone());
            blocking("A follow-up receipt", move || {
                history
                    .receipt(
                        NS,
                        &key,
                        (&a_source.transcript, 0, "user", Some("own-a"), FRAME),
                    )
                    .filter(|accepted| *accepted)
                    .map(drop)
                    .ok_or_else(|| "A follow-up receipt refused".to_string())
            })
        };
        let mut probes = Vec::new();
        for (name, n) in [("B", 1), ("C", 2)] {
            let (history, dir) = (history.clone(), dir.clone());
            probes.push(blocking(name, move || {
                settle(&attempt(
                    &history,
                    &dir,
                    channel(n),
                    channel(n) + 1,
                    "incarnation-1",
                )?)
            }));
        }
        for (name, n) in [("E", 4), ("F", 5), ("G", 6), ("H", 7)] {
            let (history, dir) = (history.clone(), dir.clone());
            probes.push(blocking(name, move || {
                attempt(&history, &dir, channel(n), channel(n) + 1, "incarnation-1").map(drop)
            }));
        }
        let clear = {
            let shared = shared.clone();
            tokio::spawn(async move {
                crate::services::discord::mailbox_clear_channel(
                    &shared,
                    &ProviderKind::Claude,
                    d_key.channel_id,
                )
                .await
            })
        };
        let held = poll_within(
            async || {
                let pending: Vec<&str> = probes
                    .iter()
                    .filter(|(_, task)| !task.is_finished())
                    .map(|(name, _)| name.as_str())
                    .chain((!clear.is_finished()).then_some("D /clear"))
                    .collect();
                if pending.is_empty() {
                    Ok(())
                } else {
                    Err(format!("pending while A is latched: {pending:?}"))
                }
            },
            WAIT_CAP,
            "independent channels under A's publish latch",
        )
        .await;
        let follow_overtook = follow.1.is_finished();
        drop(release);
        drop(watch);
        assert!(await_within(latched, WAIT_CAP).await.unwrap().is_ok());
        let mut after = Vec::new();
        for (name, task) in probes.into_iter().chain([follow]) {
            after.push((name, await_within(task, WAIT_CAP).await.unwrap()));
        }
        let cleared = await_within(clear, WAIT_CAP).await.unwrap();
        drop(custody);
        assert!(
            after.iter().all(|(_, result)| result.is_ok()),
            "setup: an operation failed even after A's latch opened: {after:?}"
        );
        assert!(
            !follow_overtook,
            "A's follow-up became durable before A's unconfirmed commit"
        );
        assert!(
            held.is_ok()
                && !cleared.persistence.failed.contains(&"native_input")
                && !cleared.persistence.count_unknown,
            "A's latched publish held other channels: {held:?}; D /clear failed={:?} count_unknown={}",
            cleared.persistence.failed,
            cleared.persistence.count_unknown
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "native-redesign RED — GREEN at P6"]
    async fn r2_finalizer_db_wait_of_one_channel_holds_no_other_native_settlement_pg() {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let dir = runtime.path().join("runtime");
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let history = Registry::runtime().unwrap();
        let shared = b2b_shared(Some(pool.clone()));
        let fixtures: Vec<_> = (0..3)
            .map(|n| {
                let channel = 9_050_200 + n;
                attempt(&history, &dir, channel, channel + 1, "incarnation-1").unwrap()
            })
            .collect();
        let mut work = Vec::new();
        for f in &fixtures {
            let (key, actor) = b2b_active(f, &shared).await;
            b2b_row(f);
            let prepared =
                NativePrepared::capture(&history, NS, f.ticket.clone(), key, Some(actor), &shared)
                    .await
                    .unwrap();
            prepared.any_key(&history).unwrap();
            let batch = channel_batch(f);
            let target = &f.ticket.source.as_ref().unwrap().target;
            let cleanup = prepared
                .admit(&batch, &batch, 0, target, &history, &shared)
                .await
                .unwrap();
            work.push((key, cleanup));
        }
        let submit = |cleanup: NativeCleanup| {
            let (shared, history) = (shared.clone(), history.clone());
            tokio::spawn(async move {
                loop {
                    match shared
                        .turn_finalizer
                        .submit_native(cleanup.clone(), history.clone(), shared.clone())
                        .await
                    {
                        Err(error) if Registry::is_native_control_busy(&error) => {
                            tokio::task::yield_now().await
                        }
                        result => break result,
                    }
                }
            })
        };
        let isolated = super::terminal::under_terminal_latch(&pool, work, submit).await;
        pool.close().await;
        db.drop().await;
        isolated.unwrap();
    }

    #[tokio::test]
    async fn contested_old_receipt_does_not_block_new_primary_done_pg() {
        for raw in [false, true] {
            contested_new_primary_done(raw).await;
        }
    }

    async fn contested_new_primary_done(raw: bool) {
        use crate::services::discord::turn_finalizer::terminal_handler::native_supply::RECEIPT_SUBMISSIONS;
        use crate::services::discord::turn_view_reconciler::note_intake_turn_started_current;
        use poise::serenity_prelude::{Http, MessageId};
        use std::io::Write;
        use std::sync::atomic::Ordering::SeqCst;

        let runtime = crate::config::TestRuntimeRootGuard::new();
        let root = runtime.path().join("runtime");
        std::fs::create_dir_all(&root).unwrap();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared = b2b_shared(Some(pool.clone()));
        let channel = 1_430_000_000_000_008_510 + 10 * u64::from(raw);
        let old = Fixture::at(root.join("injected_frames.json"), channel, false);
        let history = old.history.clone();
        let old_key = TurnKey::new(ChannelId::new(channel), channel + 1, 1);
        supply_register(&old, &shared, old_key, None).await;
        contest_frame(&old);
        let target = &old.ticket.source.as_ref().unwrap().target;
        let closed = || json!({"type":"system","subtype":"turn_duration"});
        let rows =
            |id, body, ending| {
                [
                json!({"type":"queue-operation","operation":"enqueue","content":body}),
                json!({"type":"queue-operation","operation":"dequeue"}),
                json!({"type":"user","uuid":id,"sessionId":"native","message":{"content":body}}),
                ending,
            ].iter().map(|row| format!("{row}\n")).collect::<String>()
            };
        let stop = json!({"type":"user","uuid":"old-stop","sessionId":"native","message":{"content":"[Request interrupted by user]"}});
        let mut prefix = rows("old", FRAME, stop);
        let transcript = &old.ticket.source.as_ref().unwrap().transcript;
        std::fs::write(transcript, &prefix).unwrap();
        let second = frame_on_source(&old, channel + 3, prefix.len(), "second", target.clone());
        contest_frame(&second);
        prefix.push_str(&rows("other-old", "second", closed()));
        std::fs::write(transcript, &prefix).unwrap();
        let message = channel + 2;
        let rig = raw.then(crate::services::session_host::herdr_socket_rig_tests::HerdrRig::start);
        let _registry = rig.as_ref().map(|rig| rig.registry_on_this_thread());
        let mut target = target.clone();
        if let Some(rig) = &rig {
            target["root"] = json!(rig.socket());
            super::terminal::ended_fixture(&pool, &shared, rig, channel).await;
        }
        let new = frame_on_source(&old, message, prefix.len(), "new input", target);
        let (key, actor) = b2b_active(&new, &shared).await;
        b2b_row(&new);
        supply_register(&new, &shared, key, Some(actor)).await;
        let http = Arc::new(Http::new("fixture"));
        shared
            .turn_view_reconciler
            .record_test_reactions(http.clone());
        assert!(
            note_intake_turn_started_current(
                &shared,
                &http,
                key.channel_id,
                MessageId::new(message),
                "fixture"
            )
            .await
        );
        let mut capture = SupplyCapture::new(&new, &root.join("writer"), true);
        let (counted, port) =
            super::memo_port::counted(super::memo_port::port_for(&new, &shared, &capture));
        RECEIPT_SUBMISSIONS.take();
        capture.poll_with(&port).await;
        let interrupted = history.native_settlement(NS, &old.ticket).unwrap();
        assert!(interrupted.outcome.is_none() && !interrupted.cleanup_complete);
        assert_eq!(
            RECEIPT_SUBMISSIONS.take(),
            vec![Err("native receipt ownership unresolved".to_owned()); 2]
        );
        counted.direct_snapshots.store(0, SeqCst);
        capture.poll_with(&port).await;
        assert!(RECEIPT_SUBMISSIONS.take().is_empty());
        assert_eq!(counted.direct_snapshots.load(SeqCst), 0);

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(transcript)
            .unwrap();
        let open = rows("new", "new input", closed());
        if raw {
            let (open, _) = open.trim_end().rsplit_once('\n').unwrap();
            writeln!(file, "{open}").unwrap();
            capture.poll_with(&port).await;
            let start = file.metadata().unwrap().len();
            let assistant = json!({"type":"assistant","uuid":"reply","apiBlockIndex":0,"sessionId":"native","message":{"id":"reply","role":"assistant","content":[{"type":"text","text":"streamed output"}]}});
            writeln!(file, "{assistant}").unwrap();
            capture.poll_with(&port).await;
            let source = new.ticket.source.as_ref().unwrap();
            let coord = crate::services::tui_o::writer::reply_anchor::Coord {
                source: SourceId {
                    session_id: source.session_id.clone(),
                    path: transcript.clone(),
                    dev: source.file[0],
                    ino: source.file[1],
                },
                range: start..file.metadata().unwrap().len(),
            };
            assert_eq!(capture.sources.native_reply_for_test(coord), Some(message));
            file.write_all(super::terminal::RAW_TAIL.as_bytes())
                .unwrap();
        } else {
            file.write_all(open.as_bytes()).unwrap();
        }
        capture.poll_with(&port).await;
        capture.poll_with(&port).await;
        let submissions = RECEIPT_SUBMISSIONS.take();
        let done: Vec<_> = shared
            .turn_view_reconciler
            .ops()
            .into_iter()
            .filter(|op| op.add && op.emoji == '✅')
            .map(|op| op.target.message_id.get())
            .collect();
        let pending = history.native_settlement(NS, &old.ticket).unwrap();
        let result = history.native_settlement(NS, &new.ticket).unwrap();
        pool.close().await;
        db.drop().await;
        assert!(submissions.contains(&Ok(())), "{submissions:?}");
        assert!(
            history
                .native_settlement(NS, &second.ticket)
                .unwrap()
                .outcome
                .is_none()
        );
        assert!(pending.outcome.is_none() && !pending.cleanup_complete);
        assert_eq!(done, [message], "{submissions:?}");
        let outcome = result.outcome.unwrap();
        assert_eq!(outcome.disposition, Disposition::Executed);
        assert_eq!(!outcome.extra["native_proof"]["raw"].is_null(), raw);
    }

    #[tokio::test]
    #[ignore = "native-redesign RED — GREEN at P6"]
    async fn r3_not_sent_sibling_never_contests_the_absorbed_attempt_across_restart_pg() {
        use std::io::Write;
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let root = runtime.path().join("runtime");
        let mut shared = b2b_shared(Some(pool.clone()));
        let channel = 9_050_301u64;
        let namespace = format!("claude/{}", shared.token_hash);
        let frames = root.join("injected_frames.json");
        let target = |execution| json!({"host":"herdr", "owner":"fixture-pane", "execution_nonce":execution});
        let a = Fixture::at_namespace(
            frames.clone(),
            channel,
            channel + 1,
            false,
            target("incarnation-0"),
            &namespace,
        );
        a.history
            .native_not_sent_blocking(&namespace, &a.ticket)
            .unwrap();
        let b = Fixture::at_namespace(
            frames.clone(),
            channel,
            channel + 1,
            false,
            target("incarnation-1"),
            &namespace,
        );
        let source = b.ticket.source.as_ref().unwrap();
        let pasted =
            format!("<pasted_content id=\"abcd\">\n{FRAME}\n</pasted_content id=\"abcd\">");
        let queue = |operation| json!({"type":"queue-operation", "operation":operation, "sessionId":"native"});
        let mut enqueue = queue("enqueue");
        enqueue["content"] = json!(pasted);
        let mut absorbed = queue("remove");
        absorbed["content"] = json!(pasted);
        absorbed["reason"] = json!("absorbed_mid_turn");
        let slot = [
            queue("enqueue"),
            queue("dequeue"),
            json!({"type":"user", "uuid":"slot-turn", "sessionId":"native", "message":{"content":"slot turn"}}),
        ];
        let absorption = [
            enqueue,
            absorbed,
            json!({"type":"attachment", "uuid":"own-command", "sessionId":"native", "attachment":{
                "type":"queued_command", "prompt":pasted, "commandMode":"prompt", "origin":{"kind":"human"}}}),
            json!({"type":"assistant", "uuid":"own-answer", "sessionId":"native", "apiBlockIndex":0,
                "message":{"id":"own-answer", "role":"assistant", "stop_reason":"end_turn",
                    "content":[{"type":"text", "text":"the absorbed answer"}]}}),
            json!({"type":"system", "subtype":"turn_duration"}),
        ];
        let mut transcript = std::fs::File::create(&source.transcript).unwrap();
        for row in slot {
            writeln!(transcript, "{row}").unwrap();
        }
        b.history
            .note_native_any_key(&namespace, &b.ticket)
            .unwrap();
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = 2;
        native_prepare::BootInputs::prepare_off_worker(root.clone(), 2)
            .await
            .unwrap()
            .restore(&shared)
            .await
            .unwrap();
        let mut capture = SupplyCapture::new(&b, &root.join("writer"), true);
        capture.poll(&shared).await;
        for row in absorption {
            writeln!(transcript, "{row}").unwrap();
        }
        capture.poll(&shared).await;

        let receipts: Vec<String> = b
            .history
            .native_evidence_registrations_for_test()
            .unwrap()
            .iter()
            .filter(|r| r.ticket == b.ticket)
            .flat_map(|r| r.receipts.clone())
            .collect();
        let results = [&a, &b]
            .iter()
            .filter_map(|f| {
                f.history
                    .native_settlement(&namespace, &f.ticket)
                    .unwrap()
                    .outcome
            })
            .collect::<Vec<_>>();
        let refused = boot_custody_records(&frames, "claude")
            .unwrap()
            .into_iter()
            .filter(|r| {
                r["settlement"]["not_sent"] == true
                    && r["settlement"]["ticket"]["channel_id"] == channel
            })
            .count();
        let delivered = Delivered::read(&frames, "claude")
            .unwrap()
            .contains(channel, channel + 1);
        pool.close().await;
        db.drop().await;
        assert!(
            receipts.iter().any(|row| row == "own-command"),
            "B's writer-confirmed receipt was refused beside the NotSent sibling A: receipts={receipts:?}"
        );
        assert_eq!(results.len(), 1, "one result for the original: {results:?}");
        assert_eq!(results[0].disposition, Disposition::Executed);
        assert!(
            delivered && refused == 0,
            "an InputNotSent notice stands for a delivered original: delivered={delivered} refused={refused}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "native-redesign RED — GREEN at P6"]
    async fn handler_cost_and_latch_are_independent_of_another_channels_passive() {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let measure = |name: &str, passive: usize| -> (Registry, PathBuf, Fixture, usize) {
            let dir = runtime.path().join("runtime").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("injected_frames.json");
            let history = Registry::at(path.clone());
            let b = attempt(&history, &dir, 9_050_401, 9_050_402, "incarnation-1").unwrap();
            if passive > 0 {
                seed_passive(&history, &path, &dir, passive);
            }
            let watch = Watch::new(runtime.path(), Plan::default());
            settle(&b).unwrap();
            let bytes = published_bytes(&watch);
            (history, path, b, bytes)
        };
        let (_, _, _, alone) = measure("alone", 0);
        let (history, path, b, beside) = measure("beside", PASSIVE);
        let a = attempt(
            &history,
            path.parent().unwrap(),
            9_050_403,
            9_050_404,
            "incarnation-1",
        )
        .unwrap();
        let (gate, watch, release) = latch(&path);
        let latched = {
            let (history, ticket) = (history.clone(), a.ticket.clone());
            tokio::task::spawn_blocking(move || history.note_native_any_key(NS, &ticket))
        };
        assert!(
            entered(&gate).await,
            "A's publish never reached its fsync latch"
        );
        let read = {
            let (history, ticket) = (history.clone(), b.ticket.clone());
            tokio::task::spawn_blocking(move || {
                history.try_native_settlement(NS, &ticket).map(drop)
            })
        };
        let small = poll_within(
            async || {
                if read.is_finished() {
                    Ok(())
                } else {
                    Err("B's read is pending behind A's latch".to_string())
                }
            },
            WAIT_CAP,
            "B's read under A's publish latch",
        )
        .await;
        drop(release);
        drop(watch);
        assert!(await_within(latched, WAIT_CAP).await.unwrap().is_ok());
        let read = await_within(read, WAIT_CAP).await.unwrap();
        assert!(alone > 0, "setup: B's settlement published nothing");
        assert!(
            beside < alone * 2 && small.is_ok() && read.is_ok(),
            "B's handler published {beside} bytes beside {PASSIVE} foreign passive entries vs {alone} alone; \
             B's read under A's latch: wait={small:?} result={read:?}"
        );
    }
}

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
        use crate::db::test_postgres_db::TestPostgresDb;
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
        use crate::db::test_postgres_db::TestPostgresDb;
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
