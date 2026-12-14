//! A Decision original on a queue no input owner drives is admitted only while its event is open
//! and as PG approved it; a closed or unapproved one leaves the queue unrun.
use super::*;
use crate::db::decisions::EventKind;
use crate::db::decisions::test_support::{insert_event, row};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::turn_orchestrator::{
    InterventionMode, QueuePersistenceContext, SourceMessageQueuedGeneration,
};

const TEXT: &str = "[사용자 결정 ref=r1] 질문 → 선택: A";
const ACTOR: u64 = 7;

/// The queue entry the Decision delivery makes of an approved event: its source names the origin.
fn entry(message: u64, origin: Option<String>, (actor, text): (u64, &str)) -> Intervention {
    let message = serenity::MessageId::new(message);
    let mut source = SourceMessageQueuedGeneration::user_instruction(message, 1);
    source.origin_id = origin;
    Intervention {
        author_id: serenity::UserId::new(actor),
        author_is_bot: false,
        message_id: message,
        queued_generation: 1,
        source_message_ids: vec![message],
        source_message_queued_generations: vec![source],
        source_text_segments: Vec::new(),
        text: text.to_string(),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

#[tokio::test]
async fn decision_original_leaves_the_queue_unrun_unless_its_event_is_open_pg() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _mode = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "ADK_INTAKE_ROUTING_MODE",
        std::ffi::OsStr::new("disabled"),
    );
    let root = tempfile::tempdir().expect("runtime root");
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let _config = local_admission_config_after_shared_test_env_lock(root.path());
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let http = std::sync::Arc::new(serenity::Http::new("Bot queued-decision-test"));
    let deps = super::super::super::message_handler::IntakeDeps {
        http: &http,
        cache: None,
        ctx_for_chained_dispatch: None,
        shared: &shared,
        token: "queued-decision-test",
    };
    // (case, the event's state, what the queue entry claims, admitted, the state it ends in)
    type Claim = fn(&str) -> Option<(String, u64, &'static str)>;
    fn own(_: &str) -> Option<(String, u64, &'static str)> {
        None
    }
    let cases: [(&str, &str, Claim, bool, &str); 10] = [
        ("open", "normal_wait", own, true, "may_have_sent"),
        ("failed", "failed", own, false, "failed"),
        ("unknown", "unknown_closed", own, false, "unknown_closed"),
        ("delivered", "delivered", own, false, "delivered"),
        ("closing", "closing", own, false, "closing"),
        ("journaled", "may_have_sent", own, false, "unknown_closed"),
        (
            "another body",
            "normal_wait",
            |origin| Some((origin.to_string(), ACTOR, "another body")),
            false,
            "normal_wait",
        ),
        (
            "another actor",
            "normal_wait",
            |origin| Some((origin.to_string(), ACTOR + 1, TEXT)),
            false,
            "normal_wait",
        ),
        (
            "another opinion",
            "normal_wait",
            |origin| Some((format!("{origin}:opinion:5"), ACTOR, TEXT)),
            false,
            "normal_wait",
        ),
        (
            "no event",
            "normal_wait",
            |_| Some(("decision:not-an-event".to_string(), ACTOR, TEXT)),
            false,
            "normal_wait",
        ),
    ];
    for (index, (case, state, claim, admitted, ends)) in cases.into_iter().enumerate() {
        let channel = serenity::ChannelId::new(8_211_300 + index as u64);
        let approved = (EventKind::Selection, channel.get(), ACTOR);
        let event = insert_event(&pool, approved, TEXT, state).await;
        let origin = format!("decision:{event}");
        let (origin, actor, text) = claim(&origin).unwrap_or((origin, ACTOR, TEXT));
        let persistence =
            QueuePersistenceContext::new(&ProviderKind::Claude, &shared.token_hash, None);
        let queued = entry(8_211_400 + index as u64, Some(origin), (actor, text));
        shared
            .mailbox(channel)
            .enqueue(queued, persistence.clone())
            .await;
        let taken = shared
            .mailbox(channel)
            .take_next_soft(persistence.clone())
            .await;
        let head = taken.intervention.unwrap();
        let disposition = admit_queued_intake(
            &deps,
            ProviderKind::Claude,
            channel,
            &head,
            head.author_id,
            "decision-owner".to_string(),
            false,
            false,
            taken.dispatch_lease,
        )
        .await;
        let ran = matches!(disposition, QueuedAdmissionDisposition::Admitted(_));
        assert_eq!(ran, admitted, "{case}: admitted");
        assert_eq!(row(&pool, event).await.0, ends, "{case}: event state");
        if !admitted {
            let again = shared.mailbox(channel).take_next_soft(persistence).await;
            assert!(again.intervention.is_none(), "{case}: put back");
        }
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn closed_decision_start_immediately_dispatches_next_durable_input_pg() {
    use crate::services::discord::{self, IdleQueueKickoffChannelOutcome, queue_io};
    use std::sync::Arc;
    use std::time::Duration;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let channel = serenity::ChannelId::new(8_211_359);
    let retry = entry(8_211_459, None, (ACTOR, "next original"));
    let next = retry.message_id;
    let event = insert_event(
        &pool,
        (EventKind::Selection, channel.get(), ACTOR),
        TEXT,
        "failed",
    )
    .await;
    let first = entry(8_211_458, Some(format!("decision:{event}")), (ACTOR, TEXT));
    let provider = ProviderKind::Claude;
    let persistence = QueuePersistenceContext::new(&provider, &shared.token_hash, None);
    let mailbox = shared.mailbox(channel);
    for input in [first.clone(), retry] {
        assert!(mailbox.enqueue(input, persistence.clone()).await.enqueued);
    }
    let queued = mailbox.take_next_soft(persistence).await;
    assert_eq!(
        queued.intervention.as_ref().map(|head| head.message_id),
        Some(first.message_id)
    );
    assert_eq!(
        mailbox.snapshot().await.pending_user_dispatch,
        Some(first.message_id)
    );

    let (started, mut start) = tokio::sync::mpsc::channel(1);
    let _hook = queue_io::set_idle_queue_kick_hook_for_tests(Arc::new(
        move |shared, provider, id, reason| {
            let started = started.clone();
            Box::pin(async move {
                if id != channel {
                    return None;
                }
                assert_eq!(reason, "queued_start_refused");
                let taken = discord::mailbox_ops::idle_queue_take_next_soft_if_ready(
                    &shared, &provider, id,
                )
                .await;
                let input = taken
                    .intervention
                    .as_ref()
                    .expect("the successor is immediately available");
                let claimed = discord::mailbox_try_start_turn(
                    &shared,
                    id,
                    Arc::new(crate::services::provider::CancelToken::new()),
                    input.author_id,
                    input.message_id,
                )
                .await;
                assert!(claimed);
                started
                    .try_send(input.message_id)
                    .expect("one successor start");
                Some(IdleQueueKickoffChannelOutcome { started: claimed })
            })
        },
    ));
    let kickoff = queue_io::cancel_backstop_test_support::KickoffCompletion::install(channel);
    let http = Arc::new(serenity::Http::new("Bot queued-decision-test"));
    let deps = super::super::super::message_handler::IntakeDeps {
        http: &http,
        cache: None,
        ctx_for_chained_dispatch: None,
        shared: &shared,
        token: "queued-decision-test",
    };
    let refused = admit_queued_intake(
        &deps,
        provider,
        channel,
        &first,
        first.author_id,
        "decision-owner".to_string(),
        false,
        false,
        queued.dispatch_lease,
    )
    .await;

    assert!(matches!(
        refused,
        QueuedAdmissionDisposition::ClosedDecision
    ));
    let budget = Duration::from_secs(5);
    assert_eq!(
        tokio::time::timeout(budget, start.recv())
            .await
            .expect("start was woken by refusal"),
        Some(next)
    );
    kickoff.processed(0, budget).await;
    let snapshot = mailbox.snapshot().await;
    assert_eq!(snapshot.active_user_message_id, Some(next));
    assert!(snapshot.intervention_queue.is_empty());
    assert_eq!(row(&pool, event).await.0, "failed");
    pool.close().await;
    db.drop().await;
}
