use crate::db::server_campaigns::command_transaction::StoreRequest;
use crate::db::server_campaigns::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::campaign::definition;
use crate::domain::campaign::definition::DefinitionInput;
use crate::domain::campaign::model::*;
use crate::services::campaign_execution::{commands, control::test_support as domain};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use sqlx::types::Json;

#[path = "storage_test_support.rs"]
mod storage_test_support;
use storage_test_support::*;

fn changed_render(_: &CommandOutcome) -> StoreResult<ReceiptResponse> {
    Ok(ReceiptResponse {
        status: 208,
        body: serde_json::json!({"changed_renderer": true}),
    })
}

fn failed_render(_: &CommandOutcome) -> StoreResult<ReceiptResponse> {
    Err(StoreError::InconsistentState)
}

async fn create(
    pool: &PgPool,
    id: &str,
    input: &DefinitionInput,
    key: &str,
    observed_at: DateTime<Utc>,
) -> StoreResult<CommandReply> {
    commands::create(pool, id, input, key, observed_at, render).await
}

#[tokio::test]
async fn concurrent_create_same_key_and_lost_response_replay_before_stale_pg() {
    let mut h = Harness::new().await;
    let input = domain::input();
    let (a, b) = tokio::join!(
        create(&h.pool, "campaign", &input, "create", domain::now()),
        create(&h.pool, "campaign", &input, "create", domain::now()),
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a.outcome, b.outcome);
    assert_eq!(a.response, b.response);
    assert_ne!(a.replayed, b.replayed);
    assert_eq!(applied(a.outcome.clone()).event_sequence, 1);
    applied(send(&h.pool, "edit", edit(1, "Changed after response loss")).await);
    h.reconnect().await;
    let retry = create(&h.pool, "campaign", &input, "create", domain::now())
        .await
        .unwrap();
    assert!(retry.replayed);
    assert_eq!(retry.outcome, a.outcome);
    assert_eq!(retry.response, a.response);
    let retry_with_changed_renderer = commands::create(
        &h.pool,
        "campaign",
        &input,
        "create",
        domain::now(),
        changed_render,
    )
    .await
    .unwrap();
    assert_eq!(retry_with_changed_renderer.response, a.response);
    assert_eq!(
        events(&h.pool, "campaign", None, 0, 500)
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(list(&h.pool, 100, 0).await.unwrap().len(), 1);
    assert_eq!(
        get(&h.pool, "campaign")
            .await
            .unwrap()
            .unwrap()
            .definition_revision,
        2
    );
    h.close().await;
}

#[tokio::test]
async fn concurrent_create_different_body_same_key_conflicts_pg() {
    let h = Harness::new().await;
    let input = domain::input();
    let mut other = input.clone();
    other.title = "Different body".into();
    let (a, b) = tokio::join!(
        create(&h.pool, "campaign", &input, "same", domain::now()),
        create(&h.pool, "campaign", &other, "same", domain::now()),
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    assert!(matches!(
        a.as_ref().err().or(b.as_ref().err()),
        Some(StoreError::IdempotencyConflict)
    ));
    let saved: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM server_campaign_receipts")
        .fetch_one(&h.pool)
        .await
        .unwrap();
    assert_eq!(saved, 1);
    assert_eq!(
        events(&h.pool, "campaign", None, 0, 100)
            .await
            .unwrap()
            .len(),
        1
    );
    let occupied = create(&h.pool, "campaign", &input, "another-key", domain::now())
        .await
        .unwrap();
    rejected(occupied.outcome, RejectionCode::AlreadyExists);
    h.close().await;
}

#[tokio::test]
async fn concurrent_commands_share_receipt_and_cas_loser_is_durable_pg() {
    let mut h = Harness::new().await;
    h.seed(domain::prepared()).await;
    let same = envelope("same", edit(1, "Revision two"));
    let (a, b) = tokio::join!(
        execute(&h.pool, "campaign", &same),
        execute(&h.pool, "campaign", &same)
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a.outcome, b.outcome);
    assert_ne!(a.replayed, b.replayed);
    let different = envelope("same", edit(2, "Different body"));
    assert!(matches!(
        execute(&h.pool, "campaign", &different).await,
        Err(StoreError::IdempotencyConflict)
    ));
    let left = envelope("left", edit(2, "Left"));
    let right = envelope("right", edit(2, "Right"));
    let (left_result, right_result) = tokio::join!(
        execute(&h.pool, "campaign", &left),
        execute(&h.pool, "campaign", &right)
    );
    let (left_result, right_result) = (left_result.unwrap(), right_result.unwrap());
    let loser = if matches!(left_result.outcome, CommandOutcome::Decided(Err(_))) {
        &left
    } else {
        &right
    };
    assert_eq!(
        usize::from(matches!(
            left_result.outcome,
            CommandOutcome::Decided(Ok(_))
        )) + usize::from(matches!(
            right_result.outcome,
            CommandOutcome::Decided(Ok(_))
        )),
        1
    );
    h.reconnect().await;
    let retry = execute(&h.pool, "campaign", loser).await.unwrap();
    assert!(retry.replayed);
    rejected(retry.outcome, RejectionCode::StaleDefinition);
    assert_eq!(
        events(&h.pool, "campaign", None, 0, 100)
            .await
            .unwrap()
            .len(),
        3
    );
    let first_body = envelope("body-race", edit(3, "First body"));
    let other_body = envelope("body-race", edit(3, "Other body"));
    let (first, other) = tokio::join!(
        execute(&h.pool, "campaign", &first_body),
        execute(&h.pool, "campaign", &other_body),
    );
    assert_eq!(usize::from(first.is_ok()) + usize::from(other.is_ok()), 1);
    assert!(matches!(
        first.as_ref().err().or(other.as_ref().err()),
        Some(StoreError::IdempotencyConflict)
    ));
    assert_eq!(
        get(&h.pool, "campaign")
            .await
            .unwrap()
            .unwrap()
            .definition_revision,
        4
    );
    h.close().await;
}

#[tokio::test]
async fn failed_create_and_missing_target_receipts_survive_new_pool_pg() {
    let mut h = Harness::new().await;
    let mut invalid = domain::input();
    invalid.nodes[0].acceptance.clear();
    let failed = create(&h.pool, "campaign", &invalid, "bad-create", domain::now())
        .await
        .unwrap();
    assert_eq!(
        failed.outcome,
        CommandOutcome::Decided(Err(Rejection {
            code: RejectionCode::InvalidDefinition,
            target: Some("a".into()),
            definition_error: Some(definition::DefinitionError {
                code: definition::DefinitionErrorCode::EmptyAcceptance,
                target: Some("a".into()),
                path: Vec::new(),
                pipeline_errors: Vec::new(),
            }),
        }))
    );
    let missing = envelope(
        "missing",
        Command::Start {
            expected_revision: 1,
        },
    );
    assert_eq!(
        execute(&h.pool, "campaign", &missing)
            .await
            .unwrap()
            .outcome,
        CommandOutcome::NotFound
    );
    create(
        &h.pool,
        "campaign",
        &domain::input(),
        "create",
        domain::now(),
    )
    .await
    .unwrap();
    h.reconnect().await;
    let retry = create(&h.pool, "campaign", &invalid, "bad-create", domain::now())
        .await
        .unwrap();
    assert!(retry.replayed);
    assert_eq!(retry.outcome, failed.outcome);
    let retry_with_changed_renderer = commands::create(
        &h.pool,
        "campaign",
        &invalid,
        "bad-create",
        domain::now(),
        changed_render,
    )
    .await
    .unwrap();
    assert_eq!(retry_with_changed_renderer.response, failed.response);
    assert_eq!(retry_with_changed_renderer.response.status, 409);
    assert_eq!(
        execute(&h.pool, "campaign", &missing)
            .await
            .unwrap()
            .outcome,
        CommandOutcome::NotFound
    );
    assert!(matches!(
        create(
            &h.pool,
            "campaign",
            &domain::input(),
            "bad-create",
            domain::now()
        )
        .await,
        Err(StoreError::IdempotencyConflict)
    ));
    h.close().await;
}

#[tokio::test]
async fn rollback_and_receipt_insert_failure_leave_no_partial_action_or_event_pg() {
    let h = Harness::new().await;
    let state = domain::with_action(ActionState::Claimed, false);
    let binding = domain::binding(&state);
    h.seed(state.clone()).await;
    let command = Command::AdvanceAction {
        action_id: "action".into(),
        binding: Box::new(binding),
        state: ActionState::StartPending,
    };
    let tx = h.pool.begin().await.unwrap();
    let (tx, reply) = commands::apply_in(
        tx,
        "campaign",
        "rolled-back",
        domain::now(),
        StoreRequest::Command(command.clone()),
        render,
    )
    .await
    .unwrap();
    applied(reply.outcome);
    assert_eq!(get(&h.pool, "campaign").await.unwrap(), Some(state.clone()));
    tx.rollback().await.unwrap();
    assert!(matches!(
        commands::execute(
            &h.pool,
            "campaign",
            &envelope("render-failure", command.clone()),
            failed_render
        )
        .await,
        Err(StoreError::InconsistentState)
    ));
    assert_eq!(get(&h.pool, "campaign").await.unwrap(), Some(state.clone()));
    // A failure after all state writes must roll the entire command back.
    sqlx::query("CREATE FUNCTION reject_receipt() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'injected receipt failure'; END $$")
        .execute(&h.pool).await.unwrap();
    sqlx::query("CREATE TRIGGER reject_receipt BEFORE INSERT ON server_campaign_receipts FOR EACH ROW EXECUTE FUNCTION reject_receipt()")
        .execute(&h.pool).await.unwrap();
    assert!(matches!(
        execute(&h.pool, "campaign", &envelope("injected", command.clone())).await,
        Err(StoreError::Sql(_))
    ));
    assert_eq!(get(&h.pool, "campaign").await.unwrap(), Some(state));
    assert_eq!(
        events(&h.pool, "campaign", None, 0, 100)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        action_history(&h.pool, "campaign", "run", "action", 0, 100)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        run_history(&h.pool, "campaign", "run", 0, 100)
            .await
            .unwrap()
            .len(),
        1
    );
    let receipts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM server_campaign_receipts")
        .fetch_one(&h.pool)
        .await
        .unwrap();
    assert_eq!(receipts, 0);
    sqlx::query("DROP TRIGGER reject_receipt ON server_campaign_receipts")
        .execute(&h.pool)
        .await
        .unwrap();
    applied(send(&h.pool, "injected", command).await);
    h.close().await;
}

#[tokio::test]
async fn run_lock_holds_command_until_commit_and_replays_response_loss_pg() {
    let h = Harness::new().await;
    h.seed(domain::with_action(ActionState::Claimed, false))
        .await;
    let command = stop(StopMode::Immediate);
    let tx = h.pool.begin().await.unwrap();
    let (tx, first) = commands::apply_in(
        tx,
        "campaign",
        "stop",
        domain::now(),
        StoreRequest::Command(command.clone()),
        render,
    )
    .await
    .unwrap();
    let pool = h.pool.clone();
    let mut pending =
        tokio::spawn(async move { execute(&pool, "campaign", &envelope("stop", command)).await });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut pending)
            .await
            .is_err()
    );
    tx.commit().await.unwrap();
    let second = tokio::time::timeout(std::time::Duration::from_secs(10), pending)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(second.replayed);
    assert_eq!(first.outcome, second.outcome);
    assert_eq!(
        events(&h.pool, "campaign", Some("run"), 0, 100)
            .await
            .unwrap()
            .len(),
        2
    );
    h.close().await;
}

#[tokio::test]
async fn prune_preserves_execution_failure_evidence_pins_actions_and_receipts_pg() {
    let mut h = Harness::new().await;
    let mut state = domain::with_action(ActionState::Reconciled, true);
    let binding = domain::binding(&state);
    let run = state.run.as_mut().unwrap();
    run.actions.get_mut("action").unwrap().initiation_receipt = Some("external-effect".into());
    run.actions.get_mut("action").unwrap().reconciliation = Some("effect observed".into());
    run.attempts.get_mut("attempt").unwrap().outcome = Some(AttemptOutcome::QualityFailed);
    run.sessions.push(SessionRecord {
        identity: binding.session.clone(),
        attempt_id: "attempt".into(),
        observation: SessionObservation::Gone {
            observed_at: domain::now(),
            evidence: "exact process absent".into(),
        },
    });
    state.nodes.get_mut("a").unwrap().quality_failures = 3;
    state.nodes.get_mut("a").unwrap().main_integrated = true;
    let original_pin = state.definition.clone();
    h.seed(state).await;
    let source = EvidenceRecord {
        id: "evidence".into(),
        binding: binding.clone(),
        kind: "test".into(),
        source: "fixture-log".into(),
        document: serde_json::json!({"tests": 16, "failed": 1, "server_acceptance": "unimplemented"}),
        recorded_at: domain::now(),
    };
    let historical_acceptance = EvidenceRecord {
        id: "acceptance-evidence".into(),
        kind: "historical-acceptance-fixture".into(),
        document: serde_json::json!({"ac_id": "ac-a", "fixture_accepted": true, "production_acceptance": "requires F3"}),
        ..source.clone()
    };
    for record in [&source, &historical_acceptance] {
        sqlx::query("INSERT INTO server_campaign_evidence (campaign_id, run_id, attempt_id, evidence_id, document) VALUES ($1, $2, $3, $4, $5)")
            .bind("campaign").bind("run").bind("attempt").bind(&record.id).bind(Json(record)).execute(&h.pool).await.unwrap();
    }
    let failure = envelope(
        "failure",
        Command::Start {
            expected_revision: 1,
        },
    );
    let failure_reply = execute(&h.pool, "campaign", &failure).await.unwrap();
    rejected(
        failure_reply.outcome.clone(),
        RejectionCode::ExecutionUnavailable,
    );
    applied(send(&h.pool, "stop", stop(StopMode::Immediate)).await);
    applied(
        send(
            &h.pool,
            "ack",
            Command::AcknowledgeFence {
                expected_run: binding.run_id.clone(),
                target: binding.session.gate.clone(),
                control_version: 2,
            },
        )
        .await,
    );
    applied(send(&h.pool, "fenced", Command::ConfirmStopFence).await);
    applied(send(&h.pool, "stopped", Command::ConfirmStopped).await);
    for revision in 1..=12 {
        let mut next = domain::input();
        next.goal = format!("New requirements {revision}");
        next.nodes.retain(|n| n.id != "a");
        next.nodes.iter_mut().for_each(|n| n.dependencies.clear());
        let command = Command::EditDefinition {
            expected_revision: revision,
            definition: next,
            change: Some(ChangeReason {
                reference: "https://github.com/itismyfield/AgentDesk/issues/7438".into(),
                explanation: "Replace failed node".into(),
            }),
        };
        applied(send(&h.pool, &format!("edit-{revision}"), command).await);
    }
    h.reconnect().await;
    let kept = revisions(&h.pool, "campaign").await.unwrap();
    assert_eq!(
        kept.iter().map(|r| r.revision).collect::<Vec<_>>(),
        (4..=13).rev().collect::<Vec<_>>()
    );
    let recorded = attempts(&h.pool, "campaign", "run").await.unwrap();
    assert_eq!(recorded[0].definition_pin, original_pin);
    assert_eq!(recorded[0].attempt.binding, binding);
    assert_eq!(
        recorded[0].attempt.outcome,
        Some(AttemptOutcome::QualityFailed)
    );
    assert_eq!(
        evidence(&h.pool, "campaign", "run").await.unwrap(),
        vec![historical_acceptance, source]
    );
    let old = run_history(&h.pool, "campaign", "run", 0, 500)
        .await
        .unwrap();
    assert_eq!(old.len(), 17);
    assert_eq!(
        events(&h.pool, "campaign", None, 0, 500)
            .await
            .unwrap()
            .len(),
        17
    );
    assert_eq!(old[0].nodes["a"].quality_failures, 3);
    assert!(old[0].nodes["a"].main_integrated);
    assert_eq!(old[0].definition_pin, original_pin);
    assert!(
        !get(&h.pool, "campaign")
            .await
            .unwrap()
            .unwrap()
            .nodes
            .contains_key("a")
    );
    assert!(
        action_history(&h.pool, "campaign", "run", "action", 0, 500)
            .await
            .unwrap()
            .iter()
            .all(|a| a.initiation_receipt.as_deref() == Some("external-effect"))
    );
    let retry = execute(&h.pool, "campaign", &failure).await.unwrap();
    assert!(retry.replayed);
    assert_eq!(retry.outcome, failure_reply.outcome);
    h.close().await;
}

#[tokio::test]
async fn immutable_attempt_binding_and_action_target_mismatch_roll_back_pg() {
    let h = Harness::new().await;
    let original = domain::with_action(ActionState::Claimed, false);
    h.seed(original.clone()).await;
    for rewrite_attempt in [true, false] {
        let mut wrong = original.clone();
        wrong.event_sequence += 1;
        if rewrite_attempt {
            wrong
                .run
                .as_mut()
                .unwrap()
                .attempts
                .get_mut("attempt")
                .unwrap()
                .binding
                .candidate_sha = "rewritten".into();
        } else {
            wrong
                .run
                .as_mut()
                .unwrap()
                .actions
                .get_mut("action")
                .unwrap()
                .target
                .incarnation = "another-boot".into();
        }
        let event = Event {
            sequence: 2,
            run_id: Some("run".into()),
            command_id: "fixture-rebind".into(),
            observed_at: domain::now(),
            kind: EventKind::ActionChanged {
                action_id: "action".into(),
            },
        };
        let result = CommandResult {
            definition_revision: 1,
            run_id: Some("run".into()),
            control_version: Some(1),
            event_sequence: 2,
            control: CampaignControl::Running,
        };
        let mut tx = h.pool.begin().await.unwrap();
        let decision = Decision {
            records: Vec::new(),
            state: wrong,
            events: vec![event],
            result,
        };
        assert!(matches!(
            persist_for_test(&mut tx, Some(&original), &decision).await,
            Err(StoreError::InconsistentState)
        ));
        tx.rollback().await.unwrap();
        assert_eq!(
            get(&h.pool, "campaign").await.unwrap(),
            Some(original.clone())
        );
        assert_eq!(
            run_history(&h.pool, "campaign", "run", 0, 100)
                .await
                .unwrap()
                .len(),
            1
        );
    }
    h.close().await;
}

#[tokio::test]
async fn resume_and_retry_preserve_failure_budget_and_create_no_legacy_work_pg() {
    let h = Harness::new().await;
    let mut state = domain::running();
    state.control = CampaignControl::Stopped;
    state.nodes.get_mut("a").unwrap().quality_failures = 3;
    state.nodes.get_mut("a").unwrap().disposition = NodeDisposition::Failed;
    state
        .run
        .as_mut()
        .unwrap()
        .attempts
        .get_mut("attempt")
        .unwrap()
        .outcome = Some(AttemptOutcome::QualityFailed);
    h.seed(state.clone()).await;
    for (key, command) in [
        (
            "resume",
            Command::Resume {
                expected_revision: 1,
                expected_run: "run".into(),
            },
        ),
        (
            "retry",
            Command::PrepareRetry {
                expected_revision: 1,
                expected_run: "run".into(),
                node_id: "a".into(),
            },
        ),
    ] {
        rejected(
            send(&h.pool, key, command).await,
            RejectionCode::ExecutionUnavailable,
        );
    }
    assert_eq!(get(&h.pool, "campaign").await.unwrap(), Some(state));
    for sql in [
        "SELECT COUNT(*) FROM auto_queue_entries",
        "SELECT COUNT(*) FROM task_dispatches",
        "SELECT COUNT(*) FROM dispatch_outbox",
    ] {
        let count: i64 = sqlx::query_scalar(sql).fetch_one(&h.pool).await.unwrap();
        assert_eq!(count, 0);
    }
    h.close().await;
}

#[tokio::test]
async fn execution_stays_unavailable_and_legacy_crud_cas_issue_sync_unchanged_pg() {
    use crate::db::campaigns::{self as legacy, issue_sync};
    let h = Harness::new().await;
    let mut input: legacy::CampaignInput = serde_json::from_value(serde_json::json!({
        "title": "Legacy", "status": "active", "round": 1, "auto_queue": true,
        "nodes": [{"id": "a", "title": "A", "status": "pending", "stage": "plan", "round": 1,
        "issue_url": "https://github.com/itismyfield/AgentDesk/issues/7438"}]
    }))
    .unwrap();
    let created = legacy::create(&h.pool, "campaign".into(), input.clone())
        .await
        .unwrap();
    input.auto_queue = None;
    let saved = legacy::replace(&h.pool, "campaign", created.revision, input.clone())
        .await
        .unwrap();
    assert!(saved.auto_queue);
    assert!(matches!(
        legacy::replace(&h.pool, "campaign", created.revision, input).await,
        Err(legacy::CampaignError::Conflict)
    ));
    h.seed(domain::prepared()).await;
    let before = get(&h.pool, "campaign").await.unwrap().unwrap();
    assert_eq!(before.definition.input().nodes.len(), 3);
    assert_eq!(
        before.definition.input().nodes[0].issue_url,
        before.definition.input().nodes[1].issue_url
    );
    rejected(
        send(
            &h.pool,
            "start",
            Command::Start {
                expected_revision: 1,
            },
        )
        .await,
        RejectionCode::ExecutionUnavailable,
    );
    let facts = [(
        7438,
        issue_sync::IssueFact {
            open: false,
            state_reason: Some("NOT_PLANNED".into()),
            closed_at: Some(Utc::now()),
            closing: Some(issue_sync::ClosingEvent {
                at: Utc::now(),
                closer: issue_sync::Closer::Nobody {
                    actor: Some("fixture".into()),
                },
            }),
            fetched_at: Some(Utc::now()),
        },
    )]
    .into_iter()
    .collect();
    let sync = issue_sync::apply_issue_facts(
        &h.pool,
        "itismyfield/AgentDesk",
        &facts,
        &["campaign".into()],
    )
    .await;
    assert_eq!(sync.errors, 0);
    assert_eq!(sync.changed_nodes, 1);
    assert_eq!(get(&h.pool, "campaign").await.unwrap().unwrap(), before);
    let changed = legacy::get(&h.pool, "campaign").await.unwrap();
    assert_eq!(changed.nodes[0].input.status, legacy::NodeStatus::Skipped);
    assert_eq!(legacy::history(&h.pool, "campaign").await.unwrap().len(), 3);
    for sql in [
        "SELECT COUNT(*) FROM auto_queue_entries",
        "SELECT COUNT(*) FROM task_dispatches",
        "SELECT COUNT(*) FROM dispatch_outbox",
    ] {
        let count: i64 = sqlx::query_scalar(sql).fetch_one(&h.pool).await.unwrap();
        assert_eq!(count, 0);
    }
    h.close().await;
}

/// A production database that already ran main through 0161 takes only this branch's later files.
#[tokio::test]
async fn later_branch_migrations_upgrade_a_main_database_already_at_0161_pg() {
    use crate::db::postgres;
    use sqlx::migrate::Migrator;

    type MigrationRow = (i64, Vec<u8>, bool, DateTime<Utc>, i64);
    const RECORDS: &str = "SELECT version, checksum, success, installed_on, execution_time FROM _sqlx_migrations ORDER BY version";
    let fixture = TestPostgresDb::create().await;
    let pool = postgres::connect_test_pool(&fixture.database_url, "main at 0161 upgrade")
        .await
        .unwrap();
    let embedded = sqlx::migrate!("../../migrations/postgres");
    let campaigns = 161;
    let main = Migrator::with_migrations(
        embedded
            .iter()
            .filter(|m| m.version <= campaigns)
            .cloned()
            .collect(),
    );
    main.run(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO pending_dm_replies (source_agent, user_id) VALUES ('legacy-agent', 'legacy-user')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO routines (id, script_ref, name) VALUES ('legacy-routine', 'legacy.js', 'Legacy')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO routine_runs (id, routine_id, status) VALUES ('legacy-run', 'legacy-routine', 'succeeded')")
        .execute(&pool)
        .await
        .unwrap();
    let legacy_layer: i64 = sqlx::query_scalar(
        "WITH manifest AS (
             INSERT INTO prompt_manifests (turn_id, channel_id)
             VALUES ('legacy-byte-count', '42') RETURNING id
         )
         INSERT INTO prompt_manifest_layers
             (manifest_id, layer_name, enabled, chars, content_sha256, content_visibility, full_content)
         SELECT id, 'body', TRUE, 2, 'hash', 'adk_provided', '한글' FROM manifest
         RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO kv_meta (key, value, expires_at) VALUES
         ('onboarding_command_provider_2', 'codex', NULL),
         ('onboarding_command_token_2', 'legacy-fixture', '2040-01-01 00:00:00+00')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let before = sqlx::query_as::<_, MigrationRow>(RECORDS)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(before.last().unwrap().0, campaigns);
    let mut later: Vec<i64> = embedded
        .iter()
        .map(|m| m.version)
        .filter(|v| *v > campaigns)
        .collect();
    later.dedup();
    assert!(!later.is_empty());
    assert_eq!(
        postgres::migration_status(&pool)
            .await
            .unwrap()
            .pending_versions,
        later
    );

    let kakao_index_checks = (
        177,
        &[
            "!index:kakao_calendar_operations_target",
            "index:kakao_calendar_operations_target_id_revision_key",
        ][..],
    );
    Migrator::with_migrations(
        embedded
            .iter()
            .filter(|m| m.version <= kakao_index_checks.0)
            .cloned()
            .collect(),
    )
    .run(&pool)
    .await
    .unwrap();
    assert_schema_objects(&pool, kakao_index_checks.0, kakao_index_checks.1).await;

    postgres::migrate(&pool).await.unwrap();
    let after = sqlx::query_as::<_, MigrationRow>(RECORDS)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(
        after[..before.len()],
        before[..],
        "main's journal stays as it was"
    );
    let appended: Vec<i64> = after[before.len()..].iter().map(|row| row.0).collect();
    assert_eq!(appended, later, "later files apply after 0161, in order");
    for row in &after[before.len()..] {
        let migration = embedded.iter().find(|m| m.version == row.0).unwrap();
        assert!(row.2);
        assert_eq!(row.1.as_slice(), migration.checksum.as_ref());
    }
    let dm_drop = (
        237,
        &["!table:pending_dm_replies", "!index:idx_pdr_user_status"][..],
    );
    // Each later file creates, changes, or (with `!`) drops at least one schema object.
    let expected: &[(i64, &[&str])] = &[
        (
            163,
            &["table:channel_home_preferences", "constraint:chp_mode_home"],
        ),
        (
            164,
            &[
                "column:intake_outbox.routing_state",
                "constraint:intake_routing_custody_shape",
                "function:intake_routing_bundle_pinned",
            ],
        ),
        (
            165,
            &[
                "column:message_outbox.output_origin",
                "constraint:message_outbox_output_origin_object",
            ],
        ),
        (
            166,
            &[
                "column:intake_session_owners.routing_cleanup",
                "constraint:execution_cleanup_shape",
                "function:intake_routing_bundle_retention",
            ],
        ),
        (
            167,
            &[
                "column:intake_outbox.routing_plan",
                "column:intake_session_owners.routing_notice_outbox_id",
                "constraint:input_fallback_plan_object",
                "constraint:input_fallback_notice_pointer",
            ],
        ),
        (
            168,
            &[
                "!table:meetings",
                "!table:meeting_transcripts",
                "!table:agent_quality_daily",
                "!table:quality_regression_cooldowns",
                "!table:agent_prompt_commits",
            ],
        ),
        (
            169,
            &[
                "!table:voice_turn_link",
                "!table:voice_background_handoff_meta",
                "!table:voice_transcript_announcement_meta",
                "!function:voice_background_handoff_meta_touch_updated_at",
                "!function:voice_transcript_announcement_meta_touch_updated_at",
            ],
        ),
        (
            170,
            &[
                "index:idx_routine_runs_routine_newest",
                "!index:idx_routine_runs_routine_id",
            ],
        ),
        (171, &["column:message_outbox.producer_turn_nonce"]),
        (172, &["!column:agents.xp"]),
        (173, &["column:message_outbox.body_census"]),
        (174, &["index:idx_task_dispatches_card_created"]),
        (175, &["index:idx_auto_queue_entries_card"]),
        (
            176,
            &[
                "!index:delivery_journal_obligation_order",
                "index:delivery_journal_obligation_slot_unique",
            ],
        ),
        kakao_index_checks,
        (
            178,
            &[
                "!index:idx_arce_channel_seq_desc",
                "index:uq_arce_channel_seq",
            ],
        ),
        (
            179,
            &["!index:iso_watermark", "index:iso_unique_generation"],
        ),
        (
            180,
            &[
                "!index:idx_aq_entry_dispatch_history_entry",
                "index:auto_queue_entry_dispatch_history_entry_id_dispatch_id_key",
            ],
        ),
        (
            181,
            &[
                "!index:idx_aci_card_id",
                "index:automation_candidate_iterations_card_id_iteration_key",
            ],
        ),
        (
            182,
            &[
                "!index:idx_turn_lifecycle_events_turn_id",
                "index:idx_turn_lifecycle_events_turn_channel_created_at",
            ],
        ),
        (
            183,
            &[
                "!index:idx_aq_phase_gates_run_phase",
                "index:uq_aq_phase_gates_run_phase_dispatch_key",
            ],
        ),
        (
            184,
            &[
                "constraint:auto_queue_entries_status_check",
                "constraint:auto_queue_runs_status_check",
                "constraint:message_outbox_status_check",
                "constraint:dispatch_outbox_status_check",
                "constraint:routines_status_check",
                "constraint:routine_runs_status_check",
            ],
        ),
        (
            185,
            &["constraint:auto_queue_entries_deploy_gate_unavailable_check"],
        ),
        (
            186,
            &[
                "!table:db_table_metadata",
                "!table:dispatch_queue",
                "!table:test_results",
                "!table:deferred_hooks",
                "!table:channel_recovery_custody",
            ],
        ),
        (187, &["index:idx_kanban_audit_logs_created_at"]),
        (188, &["index:idx_review_tuning_outcomes_created_at"]),
        (189, &["index:idx_review_decisions_decided_at"]),
        (190, &["index:idx_arce_at"]),
        (
            191,
            &[
                "column:routines.execution_mode",
                "column:routines.runner",
                "column:routines.headless_failure_notice_limit",
                "constraint:routines_execution_mode_check",
                "constraint:routines_runner_shape_check",
                "constraint:routines_explicit_mode_fresh_check",
                "constraint:routines_headless_failure_notice_limit_check",
                "column:routine_runs.run_spec",
            ],
        ),
        (
            192,
            &[
                "column:message_outbox.transport_state",
                "column:message_outbox.transport_message_id",
                "constraint:message_outbox_transport_state_check",
                "constraint:message_outbox_transport_ack_check",
                "index:idx_message_outbox_routine_incident",
                "function:agentdesk_guard_outbox_transport_v1",
            ],
        ),
        (193, &["column:session_transcripts.channel_context"]),
        (194, &["column:sessions.provider_resume_fence"]),
        (197, &["table:decision_forums"]),
        (
            198,
            &[
                "column:routines.provider",
                "column:routines.model",
                "constraint:routines_model_requires_provider_check",
                "column:agents.provider_channels",
            ],
        ),
        (199, &["column:provider_session_system_prompts.anchors"]),
        (
            200,
            &[
                "table:decision_input_events",
                "table:decision_delivery_attempts",
            ],
        ),
        (
            201,
            &["column:decision_delivery_attempts.holder_instance_id"],
        ),
        (202, &["table:decision_requests", "table:decision_options"]),
        (203, &["table:transcript_rotation_requests"]),
        (204, &["column:message_outbox.custody_notice_validated"]),
        (205, &["table:release_notes"]),
        (
            206,
            &[
                "table:hosted_resume_targets",
                "table:hosted_resume_plans",
                "table:hosted_resume_attempt_auth",
            ],
        ),
        (207, &["index:idx_session_transcripts_dispatch_id"]),
        (
            208,
            &[
                "table:a2ui_unit_projection",
                "table:discord_a2ui_cards",
                "table:a2ui_fallback_parts",
            ],
        ),
        (209, &["table:decision_publications"]),
        (
            210,
            &["validated_constraint:public.intake_outbox:intake_outbox_dispatched_requires_clock"],
        ),
        (
            212,
            &["validated_constraint:public.intake_outbox:intake_outbox_replay_disposition_check"],
        ),
        (
            213,
            &[
                "validated_constraint:public.task_dispatches:task_dispatches_replay_projection_check",
            ],
        ),
        (
            214,
            &["column:channel_session_clear_boundaries.recent_context"],
        ),
        (
            216,
            &["validated_constraint:public.intake_outbox:intake_outbox_admission_kind_check"],
        ),
        (
            217,
            &["validated_constraint:public.message_outbox:message_outbox_cancelled_metadata"],
        ),
        (
            218,
            &[
                "validated_constraint:public.message_outbox:message_outbox_circuit_stamp_complete",
                "validated_constraint:public.message_outbox:message_outbox_circuit_stamp_values",
            ],
        ),
        (
            219,
            &["validated_constraint:public.intake_outbox:intake_outbox_status_check"],
        ),
        (220, &["column:routines.execution_node"]),
        (221, &["index:idx_routine_runs_owned_tmux_session"]),
        (
            222,
            &[
                "column:audit_logs.detail",
                "column:audit_logs.discord_event_key",
                "constraint:audit_logs_discord_event_key_key",
            ],
        ),
        (223, &["index:idx_intake_outbox_execution_authority"]),
        (224, &["index:idx_sessions_legacy_identity"]),
        (
            225,
            &[
                "validated_constraint:public.auto_queue_entries:auto_queue_entries_status_check",
                "validated_constraint:public.auto_queue_runs:auto_queue_runs_status_check",
                "validated_constraint:public.message_outbox:message_outbox_status_check",
                "validated_constraint:public.dispatch_outbox:dispatch_outbox_status_check",
                "validated_constraint:public.routines:routines_status_check",
                "validated_constraint:public.routine_runs:routine_runs_status_check",
            ],
        ),
        (
            226,
            &[
                "!table:kakao_calendar_operations",
                "!table:kakao_calendar_targets",
                "!table:kakao_calendar_requests",
                "!table:kakao_calendar_events",
                "!table:kakao_calendar_bindings",
            ],
        ),
        (227, &["constraint:routines_script_ref_runner_check"]),
        (228, &["!constraint:routines_command_runner_inactive_check"]),
        (
            229,
            &[
                "table:github_open_issues",
                "validated_constraint:public.github_open_issues:github_open_issues_pkey",
            ],
        ),
        (
            230,
            &[
                "function:agentdesk_require_outbox_image_consumer_v1",
                "trigger:message_outbox:trg_outbox_image_consumer_v1",
            ],
        ),
        (
            232,
            &[
                "table:release_note_assets",
                "index:release_note_assets_period_end_idx",
            ],
        ),
        (233, &["constraint:campaigns_node_plans"]),
        (
            234,
            &[
                "table:agy_acp_steering",
                "column:agy_acp_steering.channel_id",
                "column:agy_acp_steering.message_id",
                "column:agy_acp_steering.turn_id",
                "column:agy_acp_steering.turn_nonce",
                "column:agy_acp_steering.execution_nonce",
                "column:agy_acp_steering.relay_log",
                "column:agy_acp_steering.original",
                "validated_constraint:public.agy_acp_steering:agy_acp_steering_pkey",
                "index:agy_acp_steering_episode",
            ],
        ),
        (
            235,
            &["not_null_column:prompt_manifest_layers.original_bytes"],
        ),
        (
            236,
            &[
                "function:adk_notify_outbox",
                "trigger:message_outbox:adk_outbox_wakeup",
                "function:adk_notify_cluster_intake",
                "trigger:intake_outbox:adk_cluster_intake_wakeup",
                "function:adk_notify_routine_due",
                "trigger:routines:adk_routine_due_wakeup",
                "function:adk_notify_routine_run",
                "trigger:routine_runs:adk_routine_run_wakeup",
            ],
        ),
        dm_drop,
        (
            238,
            &[
                "function:adk_notify_delegation_result",
                "trigger:turns:adk_delegation_result_wakeup",
                "trigger:kv_meta:adk_delegation_route_wakeup",
            ],
        ),
        (
            239,
            &[
                "not_null_column:kv_meta.key",
                "column:kv_meta.value",
                "column:kv_meta.expires_at",
            ],
        ),
        OWNER_CONTROL_WAKEUP,
        (
            241,
            &[
                "table:remote_agent_requests",
                "not_null_column:remote_agent_requests.request_id",
                "not_null_column:remote_agent_requests.discord_message_id",
                "not_null_column:remote_agent_requests.origin_guild_id",
                "not_null_column:remote_agent_requests.origin_channel_id",
                "not_null_column:remote_agent_requests.reply_bot_identity",
                "not_null_column:remote_agent_requests.service",
                "not_null_column:remote_agent_requests.home_node",
                "not_null_column:remote_agent_requests.mailbox",
                "column:remote_agent_requests.request_text",
                "not_null_column:remote_agent_requests.input_digest",
                "not_null_column:remote_agent_requests.accepted_at",
                "not_null_column:remote_agent_requests.deadline_at",
                "not_null_column:remote_agent_requests.state",
                "column:remote_agent_requests.wake_started_at",
                "not_null_column:remote_agent_requests.wake_accepted",
                "not_null_column:remote_agent_requests.progress_digests",
                "not_null_column:remote_agent_requests.progress_outbox_ids",
                "column:remote_agent_requests.reply_text",
                "column:remote_agent_requests.terminal_digest",
                "column:remote_agent_requests.settled_at",
                "column:remote_agent_requests.outbox_id",
                "index:remote_agent_requests_pkey",
                "index:remote_agent_requests_discord_message_id_key",
                "index:remote_agent_requests_outbox_id_key",
                "index:remote_agent_open_deadline",
                "index:remote_agent_open_wake",
                "index:remote_agent_progress_owner",
            ],
        ),
        PRESENCE_UNBOUND_WAKEUP,
        (
            243,
            &[
                "column:decision_publications.button_handles",
                "column:decision_publications.scan_cursor",
                "column:decision_requests.conclusion",
                "column:decision_input_events.source_message_id",
                "index:idx_decision_input_events_request",
                "column:decision_followups.outbox_id",
            ],
        ),
        (
            244,
            &["validated_constraint:public.message_outbox:message_outbox_transport_state_check"],
        ),
    ];
    for &(version, objects) in expected {
        if version != kakao_index_checks.0 {
            assert_schema_objects(&pool, version, objects).await;
        }
    }
    assert_eq!(
        expected
            .iter()
            .map(|(version, _)| *version)
            .collect::<Vec<_>>(),
        later,
        "every later file needs its own schema check"
    );
    sqlx::raw_sql(include_str!(
        "../../../migrations/postgres/0237_drop_pending_dm_replies.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    assert_schema_objects(&pool, dm_drop.0, dm_drop.1).await;
    let legacy: (Option<String>, Option<serde_json::Value>) = sqlx::query_as(
        "SELECT routines.execution_node, routine_runs.run_spec
         FROM routines JOIN routine_runs ON routines.id = routine_runs.routine_id
         WHERE routine_runs.id = 'legacy-run'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(legacy, (None, None));
    let bytes: i64 =
        sqlx::query_scalar("SELECT original_bytes FROM prompt_manifest_layers WHERE id=$1")
            .bind(legacy_layer)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(bytes, 6);
    let moved: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM kv_meta WHERE key = 'onboarding_provider_provider_2'
                        AND value = 'codex' AND expires_at IS NULL)
            AND EXISTS (SELECT 1 FROM kv_meta WHERE key = 'onboarding_provider_token_2'
                        AND value = 'legacy-fixture' AND expires_at = '2040-01-01 00:00:00+00')
            AND NOT EXISTS (SELECT 1 FROM kv_meta WHERE key IN
                            ('onboarding_command_provider_2', 'onboarding_command_token_2'))",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        moved,
        "0239 must rename both secondary keys without changing their values or expiry"
    );

    let previous = Migrator::with_migrations(
        embedded
            .iter()
            .filter(|migration| migration.version != 206)
            .cloned()
            .collect(),
    );
    let mut old_connection = pool.acquire().await.unwrap();
    assert!(matches!(
        previous.run_direct(None, &mut *old_connection, false).await,
        Err(sqlx::migrate::MigrateError::VersionMissing(206))
    ));
    old_connection.close().await.unwrap();
    postgres::migrate(&pool).await.unwrap();
    let status = postgres::migration_status(&pool).await.unwrap();
    assert!(status.pending_versions.is_empty());
    assert!(status.missing_from_resolved.is_empty());
    pool.close().await;
    fixture.drop().await;
}

async fn assert_schema_objects(pool: &PgPool, version: i64, objects: &[&str]) {
    for object in objects {
        let (kind, name) = object.split_once(':').unwrap();
        let (kind, want) = match kind.strip_prefix('!') {
            Some(kind) => (kind, false),
            None => (kind, true),
        };
        let query = match kind {
            "table" => "SELECT to_regclass($1) IS NOT NULL",
            "column" => {
                "SELECT EXISTS(SELECT 1 FROM information_schema.columns WHERE table_schema='public' AND table_name=split_part($1,'.',1) AND column_name=split_part($1,'.',2))"
            }
            "not_null_column" => {
                "SELECT EXISTS(SELECT 1 FROM information_schema.columns
                   WHERE table_schema='public' AND table_name=split_part($1,'.',1)
                     AND column_name=split_part($1,'.',2) AND is_nullable='NO')"
            }
            "constraint" => "SELECT EXISTS(SELECT 1 FROM pg_constraint WHERE conname=$1)",
            "validated_constraint" => {
                "SELECT EXISTS(SELECT 1 FROM pg_constraint
                   WHERE conrelid=to_regclass(split_part($1, ':', 1))
                     AND conname=split_part($1, ':', 2) AND convalidated)"
            }
            "trigger" => {
                "SELECT EXISTS(SELECT 1 FROM pg_trigger
                   WHERE tgrelid=to_regclass(split_part($1, ':', 1))
                     AND tgname=split_part($1, ':', 2) AND tgenabled IN ('O','A'))"
            }
            "function" => "SELECT EXISTS(SELECT 1 FROM pg_proc WHERE proname=$1)",
            "index" => {
                "SELECT EXISTS(SELECT 1 FROM pg_indexes WHERE schemaname='public' AND indexname=$1)"
            }
            other => panic!("unknown schema object kind {other}"),
        };
        let present: bool = sqlx::query_scalar(query)
            .bind(name)
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(
            present, want,
            "{version:04} must leave the schema as {object}"
        );
    }
}

#[tokio::test]
async fn migration_upgrades_main_schema_and_preserves_legacy_records_pg() {
    use crate::db::{campaigns as legacy, postgres};
    use sqlx::migrate::Migrator;

    let fixture = TestPostgresDb::create().await;
    let pool = postgres::connect_test_pool(&fixture.database_url, "server campaign upgrade")
        .await
        .unwrap();
    let embedded = sqlx::migrate!("../../migrations/postgres");
    let version = 161;
    let main = Migrator::with_migrations(
        embedded
            .iter()
            .filter(|m| m.version < version)
            .cloned()
            .collect(),
    );
    let main_max = main.iter().map(|m| m.version).max().unwrap();
    assert_eq!(main_max, 156);
    assert!(version > main_max);
    main.run(&pool).await.unwrap();
    let input = serde_json::from_value(serde_json::json!({
        "title": "Legacy before upgrade", "status": "active", "round": 1,
        "nodes": [{"id": "a", "title": "A", "status": "pending", "stage": "plan", "round": 1}]
    }))
    .unwrap();
    let saved = legacy::create(&pool, "legacy-before-upgrade".into(), input)
        .await
        .unwrap();
    let saved = serde_json::to_value(saved).unwrap();
    type MigrationRow = (i64, Vec<u8>, bool, DateTime<Utc>, i64);
    const RECORDS: &str = "SELECT version, checksum, success, installed_on, execution_time FROM _sqlx_migrations ORDER BY version";
    const TABLES: &str = "SELECT COUNT(*) FROM pg_tables WHERE schemaname = 'public' AND tablename LIKE 'server_campaign_%'";
    let before = sqlx::query_as::<_, MigrationRow>(RECORDS)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(before.last().unwrap().0, main_max);
    assert!(before.iter().all(|row| row.2));
    assert_eq!(
        sqlx::query_scalar::<_, i64>(TABLES)
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    let mut pending: Vec<i64> = embedded
        .iter()
        .map(|m| m.version)
        .filter(|v| *v >= version)
        .collect();
    pending.dedup();
    assert_eq!(
        postgres::migration_status(&pool)
            .await
            .unwrap()
            .pending_versions,
        pending
    );

    // Run the production migrator over real main records, without editing its journal.
    postgres::migrate(&pool).await.unwrap();
    let after = sqlx::query_as::<_, MigrationRow>(RECORDS)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(
        after
            .iter()
            .filter(|row| row.0 < version)
            .cloned()
            .collect::<Vec<_>>(),
        before
    );
    let added = after.iter().find(|row| row.0 == version).unwrap();
    let migration = embedded.iter().find(|m| m.version == version).unwrap();
    assert!(added.2);
    assert_eq!(added.1.as_slice(), migration.checksum.as_ref());
    assert_eq!(after.len(), before.len() + pending.len());
    assert_eq!(
        sqlx::query_scalar::<_, i64>(TABLES)
            .fetch_one(&pool)
            .await
            .unwrap(),
        11
    );
    assert_eq!(
        serde_json::to_value(legacy::get(&pool, "legacy-before-upgrade").await.unwrap()).unwrap(),
        saved
    );
    assert_eq!(
        serde_json::to_value(
            legacy::history(&pool, "legacy-before-upgrade")
                .await
                .unwrap()
        )
        .unwrap(),
        serde_json::json!([saved])
    );
    let status = postgres::migration_status(&pool).await.unwrap();
    assert!(status.pending_versions.is_empty());
    assert!(status.missing_from_resolved.is_empty());
    postgres::migrate(&pool).await.unwrap();
    assert_eq!(
        sqlx::query_as::<_, MigrationRow>(RECORDS)
            .fetch_all(&pool)
            .await
            .unwrap(),
        after
    );
    assert!(
        postgres::migration_status(&pool)
            .await
            .unwrap()
            .pending_versions
            .is_empty()
    );
    pool.close().await;
    fixture.drop().await;
}

async fn sequences(pool: &PgPool, campaign: &str, run: Option<&str>) -> Vec<u64> {
    let mut seen = Vec::new();
    let mut after = 0;
    loop {
        let page = events(pool, campaign, run, after, 500).await.unwrap();
        let Some(last) = page.last() else {
            return seen;
        };
        after = i64::try_from(last.sequence).unwrap();
        seen.extend(page.iter().map(|event| event.sequence));
    }
}

/// Retention keeps each campaign's newest 5,000 event and history rows plus its current run's
/// rows; the cursor readers answer from what is left, and protection follows the current run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retention_keeps_the_newest_campaign_rows_and_the_whole_current_run_pg() {
    let h = Harness::new().await;
    h.seed(domain::with_action(ActionState::Reconciled, true))
        .await;
    // `old-run` holds 100..=5104 (plus `action-b` at 104 and 105), the current `run` 10..=12 and
    // a run-less event 20; `campaign-2` reuses the ids with three `old-run` rows per table.
    sqlx::raw_sql(
        "INSERT INTO server_campaign_runs (campaign_id, run_id, document, nodes, definition_pin)
             SELECT campaign_id, 'old-run', jsonb_set(document, '{id}', '\"old-run\"'), nodes,
                    definition_pin FROM server_campaign_runs WHERE run_id = 'run';
         INSERT INTO server_campaign_actions (campaign_id, run_id, action_id, document)
             SELECT campaign_id, 'old-run', action_id, document FROM server_campaign_actions
             WHERE run_id = 'run'
             UNION ALL SELECT campaign_id, 'old-run', 'action-b', document
             FROM server_campaign_actions WHERE run_id = 'run';
         CREATE TEMP TABLE seed_docs AS
             SELECT (SELECT document FROM server_campaign_events LIMIT 1) AS event_doc,
                    (SELECT document FROM server_campaign_run_history LIMIT 1) AS run_doc,
                    (SELECT nodes FROM server_campaign_run_history LIMIT 1) AS nodes,
                    (SELECT definition_pin FROM server_campaign_run_history LIMIT 1) AS pin,
                    (SELECT document FROM server_campaign_action_history LIMIT 1) AS action_doc;
         DELETE FROM server_campaign_events;
         DELETE FROM server_campaign_run_history;
         DELETE FROM server_campaign_action_history;
         INSERT INTO server_campaign_events (campaign_id, sequence, run_id, document)
             SELECT 'campaign', s.seq, s.run_id, jsonb_set(jsonb_set(d.event_doc, '{sequence}',
                    to_jsonb(s.seq)), '{run_id}', COALESCE(to_jsonb(s.run_id), 'null'::jsonb))
             FROM seed_docs d, (SELECT g AS seq, 'old-run' AS run_id FROM generate_series(100, 5104) g
                 UNION ALL SELECT g, 'run' FROM generate_series(10, 12) g
                 UNION ALL SELECT 20, NULL) s;
         INSERT INTO server_campaign_run_history
                 (campaign_id, run_id, sequence, document, nodes, definition_pin)
             SELECT 'campaign', s.run_id, s.seq, d.run_doc, d.nodes, d.pin
             FROM seed_docs d, (SELECT g AS seq, 'old-run' AS run_id FROM generate_series(100, 5104) g
                 UNION ALL SELECT g, 'run' FROM generate_series(10, 12) g) s;
         INSERT INTO server_campaign_action_history
                 (campaign_id, run_id, action_id, sequence, document)
             SELECT 'campaign', s.run_id, s.action_id, s.seq, d.action_doc
             FROM seed_docs d, (SELECT g AS seq, 'old-run' AS run_id, 'action' AS action_id
                     FROM generate_series(100, 5104) g
                 UNION ALL SELECT g, 'old-run', 'action-b' FROM generate_series(104, 105) g
                 UNION ALL SELECT g, 'run', 'action' FROM generate_series(10, 12) g) s;
         INSERT INTO server_campaign_keys (campaign_id) VALUES ('campaign-2');
         INSERT INTO server_campaign_runs (campaign_id, run_id, document, nodes, definition_pin)
             SELECT 'campaign-2', run_id, document, nodes, definition_pin
             FROM server_campaign_runs WHERE campaign_id = 'campaign';
         INSERT INTO server_campaign_definitions (campaign_id, revision, definition, control,
                 run_id, nodes, event_sequence, last_event_at)
             SELECT 'campaign-2', revision, definition, control, run_id, nodes, event_sequence,
                    last_event_at FROM server_campaign_definitions WHERE campaign_id = 'campaign';
         INSERT INTO server_campaign_actions (campaign_id, run_id, action_id, document)
             SELECT 'campaign-2', run_id, action_id, document FROM server_campaign_actions
             WHERE campaign_id = 'campaign' AND run_id = 'old-run' AND action_id = 'action';
         INSERT INTO server_campaign_events (campaign_id, sequence, run_id, document)
             SELECT 'campaign-2', g, 'old-run', jsonb_set(jsonb_set(d.event_doc, '{sequence}',
                    to_jsonb(g)), '{run_id}', '\"old-run\"')
             FROM seed_docs d, generate_series(10, 12) g;
         INSERT INTO server_campaign_run_history
                 (campaign_id, run_id, sequence, document, nodes, definition_pin)
             SELECT 'campaign-2', 'old-run', g, d.run_doc, d.nodes, d.pin
             FROM seed_docs d, generate_series(10, 12) g;
         INSERT INTO server_campaign_action_history
                 (campaign_id, run_id, action_id, sequence, document)
             SELECT 'campaign-2', 'old-run', 'action', g, d.action_doc
             FROM seed_docs d, generate_series(10, 12) g;",
    )
    .execute(&h.pool)
    .await
    .unwrap();

    let readers = |pool: PgPool| async move {
        (
            sequences(&pool, "campaign", Some("run")).await,
            run_history(&pool, "campaign", "run", 0, 500).await.unwrap(),
            action_history(&pool, "campaign", "run", "action", 0, 500)
                .await
                .unwrap(),
        )
    };
    let second = |pool: PgPool| async move {
        let keys: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT 'run_history', run_id, sequence FROM server_campaign_run_history
             WHERE campaign_id = 'campaign-2'
             UNION ALL SELECT 'action_history:' || action_id, run_id, sequence
             FROM server_campaign_action_history WHERE campaign_id = 'campaign-2'
             ORDER BY 1, 2, 3",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        (sequences(&pool, "campaign-2", None).await, keys)
    };
    let second_before = second(h.pool.clone()).await;
    assert_eq!(second_before.0, vec![10, 11, 12]);
    let before = readers(h.pool.clone()).await;
    let all_before = sequences(&h.pool, "campaign", None).await;
    assert_eq!(before.0, vec![10, 11, 12]);

    let dry = crate::services::maintenance::jobs::db_retention::db_retention_job(&h.pool, true)
        .await
        .unwrap();
    let counts = |report: &crate::services::maintenance::jobs::db_retention::RetentionReport,
                  action: &str| {
        [
            "server_campaign_events",
            "server_campaign_run_history",
            "server_campaign_action_history",
        ]
        .map(|table| report.get(table, action).map(|t| t.rows_affected))
    };
    assert_eq!(counts(&dry, "delete_would"), [Some(6), Some(5), Some(7)]);
    assert_eq!(
        sequences(&h.pool, "campaign", None).await,
        all_before,
        "dry-run deletes nothing"
    );

    let live = crate::services::maintenance::jobs::db_retention::db_retention_job(&h.pool, false)
        .await
        .unwrap();
    assert_eq!(
        readers(h.pool.clone()).await,
        before,
        "the current run reads the same"
    );
    let kept: Vec<u64> = all_before
        .iter()
        .copied()
        .filter(|seq| !(100..=104).contains(seq) && *seq != 20)
        .collect();
    assert_eq!(
        sequences(&h.pool, "campaign", None).await,
        kept,
        "the cursor walks what is left"
    );
    // An `after` older than the oldest kept old-run row starts at that row (the gap is silent).
    let resumed = events(&h.pool, "campaign", None, 13, 1).await.unwrap();
    assert_eq!(resumed[0].sequence, 105);
    let old_actions: Vec<(String, i64)> = sqlx::query_as(
        "SELECT action_id, sequence FROM server_campaign_action_history
         WHERE campaign_id = 'campaign' AND run_id = 'old-run' AND sequence <= 106
         ORDER BY sequence, action_id",
    )
    .fetch_all(&h.pool)
    .await
    .unwrap();
    assert_eq!(
        old_actions,
        vec![("action-b".to_string(), 105), ("action".to_string(), 106)],
        "ties at one sequence keep the larger action id"
    );
    assert_eq!(counts(&live, "delete"), [Some(6), Some(5), Some(7)]);
    assert_eq!(
        second(h.pool.clone()).await,
        second_before,
        "each campaign is ranked on its own, so the small campaign keeps every row"
    );

    // Once the campaign points at `old-run`, `run`'s rows are no longer protected.
    sqlx::query(
        "UPDATE server_campaign_definitions SET run_id = 'old-run' WHERE campaign_id = 'campaign'",
    )
    .execute(&h.pool)
    .await
    .unwrap();
    let next = crate::services::maintenance::jobs::db_retention::db_retention_job(&h.pool, false)
        .await
        .unwrap();
    assert_eq!(counts(&next, "delete"), [Some(3), Some(3), Some(3)]);
    assert!(sequences(&h.pool, "campaign", Some("run")).await.is_empty());
    assert_eq!(second(h.pool.clone()).await, second_before);
    h.close().await;
}
