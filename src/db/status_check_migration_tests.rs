use crate::db::test_postgres_db::TestPostgresDb;
use sqlx::{AssertSqlSafe, PgPool};

const STATUS_CHECKS: &str = include_str!("../../migrations/postgres/0184_core_status_checks.sql");
const INSERT_AUTO_QUEUE_RUN: &str =
    "INSERT INTO auto_queue_runs (id, status) VALUES ($2, $1) RETURNING id";

struct StatusTable {
    name: &'static str,
    allowed: Vec<&'static str>,
    /// `$1` is the status and `$2` a unique key; returns the row id as text. `None` means
    /// raw INSERT is closed by the repository guard, so rows come from the service helper.
    insert: Option<&'static str>,
}

fn status_tables() -> Vec<StatusTable> {
    vec![
        StatusTable {
            name: "auto_queue_entries",
            allowed: vec![
                "pending",
                "dispatched",
                "done",
                "skipped",
                "failed",
                "user_cancelled",
                "cancelled",
            ],
            insert: Some(
                "INSERT INTO auto_queue_entries (id, status) VALUES ($2, $1) RETURNING id",
            ),
        },
        StatusTable {
            name: "auto_queue_runs",
            allowed: vec![
                "generated",
                "pending",
                "active",
                "paused",
                "restoring",
                "completed",
                "cancelled",
            ],
            insert: Some(INSERT_AUTO_QUEUE_RUN),
        },
        StatusTable {
            name: "message_outbox",
            allowed: vec![
                "pending",
                "held",
                "processing",
                "sent",
                "failed",
                "cancelled",
                "delivered",
            ],
            insert: None,
        },
        StatusTable {
            name: "dispatch_outbox",
            allowed: vec![
                "pending",
                "processing",
                "done",
                "failed",
                "acknowledged",
                "claimed",
            ],
            insert: Some(
                "INSERT INTO dispatch_outbox (dispatch_id, action, status)
                 VALUES ($2, 'status_reaction', $1) RETURNING id::TEXT",
            ),
        },
        StatusTable {
            name: "routines",
            allowed: vec!["enabled", "paused", "detached"],
            insert: Some(
                "INSERT INTO routines (id, script_ref, name, status)
                 VALUES ($2, 'routine.js', $2, $1) RETURNING id",
            ),
        },
        StatusTable {
            name: "routine_runs",
            allowed: vec![
                "running",
                "succeeded",
                "failed",
                "skipped",
                "paused",
                "interrupted",
                "error",
            ],
            insert: Some(
                "INSERT INTO routine_runs (id, routine_id, status)
                 VALUES ($2, 'status-check-routine', $1) RETURNING id",
            ),
        },
    ]
}

async fn insert_row(
    pool: &PgPool,
    insert: &'static str,
    status: &str,
) -> Result<String, sqlx::Error> {
    sqlx::query_scalar(insert)
        .bind(status)
        .bind(uuid::Uuid::new_v4().to_string())
        .fetch_one(pool)
        .await
}

async fn base_row(pool: &PgPool, table: &StatusTable) -> String {
    if let Some(insert) = table.insert {
        return insert_row(pool, insert, table.allowed[0]).await.unwrap();
    }
    let content = uuid::Uuid::new_v4().to_string();
    let id = crate::services::message_outbox::enqueue_outbox_pg_returning_id(
        pool,
        crate::services::message_outbox::OutboxMessage {
            target: "channel:1",
            content: &content,
            bot: "notify",
            source: "routine-runtime",
            reason_code: Some("routine.result"),
            session_key: None,
        },
    )
    .await
    .unwrap()
    .expect("enqueue a message_outbox row");
    id.to_string()
}

async fn set_status(
    pool: &PgPool,
    table: &str,
    id: &str,
    status: &str,
) -> Result<u64, sqlx::Error> {
    let cancelled = if table == "message_outbox" {
        ", cancelled_at = CASE WHEN $1 = 'cancelled' THEN NOW() ELSE cancelled_at END"
    } else {
        ""
    };
    sqlx::query(AssertSqlSafe(format!(
        "UPDATE {table} SET status = $1{cancelled} WHERE id::TEXT = $2"
    )))
    .bind(status)
    .bind(id)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

fn assert_status_check_rejected(result: Result<impl std::fmt::Debug, sqlx::Error>, table: &str) {
    let error = result.expect_err("bogus status must be rejected");
    let db = error.as_database_error().expect("database error");
    assert_eq!(db.code().as_deref(), Some("23514"), "{table}: {db}");
    assert_eq!(
        db.constraint(),
        Some(format!("{table}_status_check").as_str())
    );
}

fn add_statement(table: &str) -> &'static str {
    let head = format!("ALTER TABLE {table}\n");
    let start = STATUS_CHECKS
        .find(&head)
        .unwrap_or_else(|| panic!("0184 has no statement for {table}"));
    let len = STATUS_CHECKS[start..].find(';').unwrap();
    &STATUS_CHECKS[start..start + len]
}

async fn migrated_pool() -> (TestPostgresDb, PgPool) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query("INSERT INTO routines (id, script_ref, name) VALUES ('status-check-routine', 'routine.js', 'status-check-routine')")
        .execute(&pool)
        .await
        .unwrap();
    (db, pool)
}

#[tokio::test]
async fn core_status_checks_admit_every_writer_and_past_value_and_reject_others_pg() {
    let (db, pool) = migrated_pool().await;
    for table in status_tables() {
        let row = base_row(&pool, &table).await;
        for status in &table.allowed {
            if let Some(insert) = table.insert {
                insert_row(&pool, insert, status)
                    .await
                    .unwrap_or_else(|error| panic!("{} INSERT {status}: {error}", table.name));
            }
            let updated = set_status(&pool, table.name, &row, status)
                .await
                .unwrap_or_else(|error| panic!("{} UPDATE {status}: {error}", table.name));
            assert_eq!(updated, 1, "{} UPDATE {status}", table.name);
        }
        if let Some(insert) = table.insert {
            assert_status_check_rejected(insert_row(&pool, insert, "bogus").await, table.name);
        }
        assert_status_check_rejected(
            set_status(&pool, table.name, &row, "bogus").await,
            table.name,
        );
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn core_status_checks_add_over_legacy_rows_and_let_them_move_into_the_set_pg() {
    let (db, pool) = migrated_pool().await;
    for table in status_tables() {
        let row = base_row(&pool, &table).await;
        let name = format!("{}_status_check", table.name);
        sqlx::query(AssertSqlSafe(format!(
            "ALTER TABLE {} DROP CONSTRAINT {name}",
            table.name
        )))
        .execute(&pool)
        .await
        .unwrap();
        set_status(&pool, table.name, &row, "legacy_unknown")
            .await
            .unwrap();
        sqlx::raw_sql(AssertSqlSafe(add_statement(table.name).to_string()))
            .execute(&pool)
            .await
            .unwrap_or_else(|error| panic!("0184 ADD over a legacy {} row: {error}", table.name));
        let validated: bool =
            sqlx::query_scalar("SELECT convalidated FROM pg_constraint WHERE conname = $1")
                .bind(&name)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(!validated, "{name} must stay NOT VALID");
        let updated = set_status(&pool, table.name, &row, table.allowed[0])
            .await
            .unwrap();
        assert_eq!(updated, 1, "{} legacy row moves into the set", table.name);
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn auto_queue_run_status_constraint_rejects_new_rows_after_0184_upgrade_pg() {
    let db = TestPostgresDb::create().await;
    let pool =
        crate::db::postgres::connect_test_pool(&db.database_url, "auto-queue run status upgrade")
            .await
            .expect("connect to the empty test database");
    let migrator = sqlx::migrate!("../../migrations/postgres");

    migrator
        .run_to(183, &pool)
        .await
        .expect("apply migrations through 0183");
    let legacy_id = insert_row(&pool, INSERT_AUTO_QUEUE_RUN, "legacy_unknown")
        .await
        .expect("insert a legacy run before the constraint exists");
    migrator
        .run_to(184, &pool)
        .await
        .expect("apply 0184 over the legacy run");

    let validated: bool = sqlx::query_scalar(
        "SELECT convalidated FROM pg_constraint
         WHERE conrelid = 'auto_queue_runs'::regclass
           AND conname = 'auto_queue_runs_status_check'",
    )
    .fetch_one(&pool)
    .await
    .expect("read the CHECK installed by 0184");
    assert!(!validated, "0184 must leave the CHECK NOT VALID");
    let status: String = sqlx::query_scalar("SELECT status FROM auto_queue_runs WHERE id = $1")
        .bind(legacy_id)
        .fetch_one(&pool)
        .await
        .expect("read the legacy run after upgrade");
    assert_eq!(status, "legacy_unknown");
    assert_status_check_rejected(
        insert_row(&pool, INSERT_AUTO_QUEUE_RUN, "legacy_unknown").await,
        "auto_queue_runs",
    );

    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn core_status_checks_are_validated_after_full_migration_pg() {
    let (db, pool) = migrated_pool().await;
    let names: Vec<String> = status_tables()
        .iter()
        .map(|table| format!("{}_status_check", table.name))
        .collect();
    let rows: Vec<(String, bool)> = sqlx::query_as(
        "SELECT conname::TEXT, convalidated FROM pg_constraint
         WHERE connamespace = 'public'::regnamespace AND conname = ANY($1)
         ORDER BY conname",
    )
    .bind(&names)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), names.len(), "every 0184 CHECK is installed");
    let unvalidated: Vec<&str> = rows
        .iter()
        .filter(|(_, validated)| !validated)
        .map(|(name, _)| name.as_str())
        .collect();
    assert!(
        unvalidated.is_empty(),
        "NOT VALID 0184 CHECKs remain: {unvalidated:?}"
    );
    pool.close().await;
    db.drop().await;
}

const PRESENCE_UNBOUND_WAKEUP: (i64, &[&str]) = (
    242,
    &[
        "function:adk_notify_presence_unbound",
        "trigger:sessions:adk_presence_sessions_wakeup",
        "trigger:session_key_aliases:adk_presence_aliases_wakeup",
        "trigger:routine_runs:adk_presence_runs_wakeup",
    ],
);

const OWNER_CONTROL_WAKEUP: (i64, &[&str]) = (
    240,
    &[
        "function:adk_notify_owner_control",
        "trigger:intake_session_owners:adk_owner_control_wakeup",
        "trigger:intake_outbox:adk_owner_intake_wakeup",
    ],
);

#[tokio::test]
async fn later_branch_migrations_upgrade_a_main_database_already_at_0161_pg() {
    use crate::db::postgres;
    use sqlx::migrate::Migrator;

    type MigrationRow = (i64, Vec<u8>, bool, chrono::DateTime<chrono::Utc>, i64);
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
    let old_cards = (
        208,
        &[
            "table:a2ui_unit_projection",
            "table:discord_a2ui_cards",
            "table:a2ui_fallback_parts",
        ][..],
    );
    Migrator::with_migrations(
        embedded
            .iter()
            .filter(|m| m.version <= old_cards.0)
            .cloned()
            .collect(),
    )
    .run(&pool)
    .await
    .unwrap();
    assert_schema_objects(&pool, old_cards.0, old_cards.1).await;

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
        old_cards,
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
                "constraint:message_outbox_transport_state_check",
                "trigger:message_outbox:trg_outbox_transport_guard_delete_v1",
            ],
        ),
        (
            244,
            &[
                "validated_constraint:public.provider_session_system_prompts:provider_session_system_prompts_provider_check",
            ],
        ),
        (
            245,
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
            246,
            &["validated_constraint:public.message_outbox:message_outbox_transport_state_check"],
        ),
        (
            247,
            &[
                "table:rate_limit_cache_external",
                "table:rate_limit_cache_sources",
                "function:rate_limit_cache_at",
            ],
        ),
        (
            248,
            &["enum:public.agent_quality_event_type:agy_delivery_unconfirmed_post"],
        ),
        (249, &["not_null_column:decision_requests.record_only"]),
        (
            250,
            &[
                "column:routines.wake_on_check",
                "column:routines.one_shot",
                "column:routines.expires_at",
                "constraint:routines_wake_lifecycle_check",
            ],
        ),
        (
            251,
            &[
                "not_null_column:decision_requests.images",
                "not_null_column:decision_requests.uploads",
            ],
        ),
        (252, &["column:decision_requests.campaign_wait"]),
        (253, &["not_null_column:routines.post_prompt"]),
        (
            254,
            &[
                "column:decision_requests.expires_at",
                "column:routine_runs.decision_request_id",
                "index:idx_routine_runs_decision_request",
                "function:adk_notify_decision_selected",
                "trigger:decision_input_events:adk_decision_selected_wakeup",
            ],
        ),
        (
            255,
            &[
                "!table:resource_locks",
                "!table:test_phase_runs",
                "!table:messages",
                "!table:message_outbox_redrive_audit",
                "!table:dispatch_semaphore_holdings",
                "table:issue_specs",
                "table:transcript_rotation_requests",
            ],
        ),
        (256, &["column_default:message_outbox.bot.command"]),
        (
            257,
            &[
                "!table:a2ui_unit_projection",
                "!table:discord_a2ui_cards",
                "!table:a2ui_fallback_parts",
                "table:discord_chat_cards",
                "not_null_column:discord_chat_cards.displayed_revision",
                "not_null_column:discord_chat_cards.delivery_state",
            ],
        ),
    ];
    for &(version, objects) in expected {
        if version != kakao_index_checks.0 && version != old_cards.0 {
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
    sqlx::query(
        "INSERT INTO provider_session_system_prompts
         (provider, channel_id, provider_session_id, source_turn_id, started_at, system_prompt, anchor_count)
         VALUES ('antigravity', '41', 'agy-session', 'agy-turn', now(), 'launch policy', 0)",
    )
    .execute(&pool)
    .await
    .expect("0244 must allow antigravity session prompts after upgrade");
    sqlx::raw_sql(include_str!(
        "../../migrations/postgres/0237_drop_pending_dm_replies.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    assert_schema_objects(&pool, dm_drop.0, dm_drop.1).await;
    let legacy: (Option<String>, Option<serde_json::Value>, bool) = sqlx::query_as(
        "SELECT routines.execution_node, routine_runs.run_spec, routines.post_prompt
         FROM routines JOIN routine_runs ON routines.id = routine_runs.routine_id
         WHERE routine_runs.id = 'legacy-run'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(legacy, (None, None, true));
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
            "column_default" => {
                "SELECT EXISTS(SELECT 1 FROM information_schema.columns
                   WHERE table_schema='public' AND table_name=split_part($1,'.',1)
                     AND column_name=split_part($1,'.',2)
                     AND column_default=quote_literal(split_part($1,'.',3)) || '::text')"
            }
            "constraint" => "SELECT EXISTS(SELECT 1 FROM pg_constraint WHERE conname=$1)",
            "enum" => {
                "SELECT EXISTS(SELECT 1 FROM pg_enum
                   WHERE enumtypid=to_regtype(split_part($1, ':', 1))
                     AND enumlabel=split_part($1, ':', 2))"
            }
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
            other => panic!("{version:04}: unknown schema object kind {other} for {name}"),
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
    type MigrationRow = (i64, Vec<u8>, bool, chrono::DateTime<chrono::Utc>, i64);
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
