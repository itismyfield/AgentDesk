use crate::services::discord::SharedData;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::discord::turn_bridge::headless_delivery::durable_outbox::{
    enqueue_headless_outbox, enqueue_headless_outbox_with_origin,
};
#[cfg(unix)]
use crate::services::discord::turn_bridge::headless_delivery::outcome::HeadlessDeliveryOutcome;
use crate::services::discord::turn_bridge::headless_delivery::{
    HeadlessDeliveryArguments, HeadlessDeliveryInputs, assemble_headless_delivery_arguments,
    durable_outbox, enqueue_claimed_headless_delivery, enqueue_headless_delivery,
};
use crate::services::message_outbox::{OutboxEnqueueOutcome, OutboxMessage};
use crate::services::provider::{CancelToken, ProviderKind};
use poise::serenity_prelude::{ChannelId, MessageId};
use std::sync::Arc;

#[path = "observation_tests.rs"]
mod observation_tests;

#[tokio::test]
async fn tui_no_direct_enqueue_keeps_source_until_real_worker_delivery_pg() {
    use crate::server::outbox_worker::{drain_message_outbox_once, origin_fixture::Discord};
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::cluster::intake_router_hook::owner_record::output;
    use crate::services::discord::outbound::raw_output::test_support as recording;
    if recording::isolated(
        concat!(
            module_path!(),
            "::tui_no_direct_enqueue_keeps_source_until_real_worker_delivery_pg"
        )
        .trim_start_matches("agentdesk::"),
    ) {
        return;
    }
    let (_db, pool, _origin) = output::tests::fixture("72280700").await;
    let log = recording::journal().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let mut state = test_inflight_state();
    state.runtime_kind = Some(RuntimeHandoffKind::ClaudeTui);
    state.runtime_kind_unknown_on_disk = false;
    state.delivery_bot = Some("notify".into());
    let provider = ProviderKind::Claude;
    let arguments = assemble_headless_delivery_arguments(
        &state,
        HeadlessDeliveryInputs {
            shared: &shared,
            channel_id: ChannelId::new(72280700),
            owning_user_msg_id: Some(MessageId::new(90001)),
            session_key: None,
            provider: &provider,
            content: "census answer",
            cancel_token: None,
        },
    );
    let mock = Discord::new().await;
    let registry = mock.registry().await;
    let consume = async {
        let row: serde_json::Value =
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let row: Option<serde_json::Value> = sqlx::query_scalar(
                        "SELECT to_jsonb(m) FROM message_outbox m WHERE content='census answer'",
                    )
                    .fetch_optional(&pool)
                    .await
                    .unwrap();
                    if let Some(row) = row {
                        break row;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        assert_eq!(
            row["body_census"]["tag"]["binding_mode"], "TUI",
            "a no-direct TUI answer must not lose its source at enqueue"
        );
        assert!(mock.posts().is_empty(), "enqueue is not a wire success");
        assert_eq!(
            drain_message_outbox_once(&Arc::new(pool.clone()), &registry, "census-worker").await,
            1
        );
    };
    let (outcome, ()) = tokio::join!(enqueue_claimed_headless_delivery(None, arguments), consume);
    assert!(matches!(outcome, HeadlessDeliveryOutcome::Delivered));
    recording::flushed().await;
    let rows: Vec<serde_json::Value> = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .filter(|v: &serde_json::Value| v["kind"] == "target")
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["outcome"], "confirmed");
    assert_eq!(rows[1]["census"]["site"], "W17");
    assert_eq!(rows[1]["census"]["binding_mode"], "TUI");
}

fn test_delivery_arguments<'a>(
    shared: &'a Arc<SharedData>,
    state: &'a InflightTurnState,
    provider: &'a ProviderKind,
    content: &'a str,
    cancel_token: Option<&'a CancelToken>,
) -> HeadlessDeliveryArguments<'a> {
    assemble_headless_delivery_arguments(
        state,
        HeadlessDeliveryInputs {
            shared,
            channel_id: ChannelId::new(5191),
            owning_user_msg_id: Some(MessageId::new(8)),
            session_key: Some("headless-seam-test"),
            provider,
            content,
            cancel_token,
        },
    )
}

fn test_inflight_state() -> InflightTurnState {
    InflightTurnState::new(
        ProviderKind::Claude,
        5191,
        None,
        7,
        8,
        9,
        "prompt".to_string(),
        None,
        None,
        None,
        None,
        0,
    )
}

#[tokio::test]
async fn source_lookup_error_preserves_for_retry_and_cancellation_precedes_lookup() {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(150))
        .connect_lazy("postgresql://postgres@127.0.0.1:1/agentdesk_headless_pg_error")
        .expect("construct unreachable PostgreSQL pool");
    let shared = crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool));
    let state = test_inflight_state();
    let provider = ProviderKind::Claude;

    let outcome = enqueue_headless_delivery(test_delivery_arguments(
        &shared, &state, &provider, "answer", None,
    ))
    .await;

    assert_eq!(
        outcome,
        HeadlessDeliveryOutcome::Ambiguous {
            surfaced_error: Some(sqlx::Error::PoolTimedOut.to_string()),
        },
        "an unknown original admission cannot authorize the direct fallback"
    );
    let cancel = CancelToken::new();
    cancel
        .cancelled
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let outcome = enqueue_headless_delivery(test_delivery_arguments(
        &shared,
        &state,
        &provider,
        "answer",
        Some(&cancel),
    ))
    .await;
    assert_eq!(outcome, HeadlessDeliveryOutcome::Cancelled);
}

async fn durable_test_pool(
    name: &str,
) -> Option<(
    crate::dispatch::test_support::DispatchPostgresTestDb,
    sqlx::PgPool,
)> {
    let pg_db = crate::dispatch::test_support::DispatchPostgresTestDb::try_create(
        name,
        "durable headless outbox production seam tests",
    )
    .await?;
    let pool = pg_db.connect_and_migrate().await;
    Some((pg_db, pool))
}

async fn durable_enqueue_with(
    pool: &sqlx::PgPool,
    content: &str,
    target: &str,
    owner: Option<u64>,
    session_key: Option<&str>,
    provider: &ProviderKind,
    generation: u64,
    enabled: bool,
) -> OutboxEnqueueOutcome {
    durable_outbox::enqueue_headless_outbox_with_rollout(
        pool,
        OutboxMessage {
            target,
            content,
            bot: "claude",
            source: "headless_turn",
            reason_code: Some("headless.delivery"),
            session_key,
        },
        owner.map(MessageId::new),
        provider,
        generation,
        None,
        (enabled, None),
    )
    .await
    .unwrap()
}

async fn durable_enqueue(
    pool: &sqlx::PgPool,
    content: &str,
    owner: u64,
    session_key: Option<&str>,
) -> OutboxEnqueueOutcome {
    durable_enqueue_with(
        pool,
        content,
        "channel:5191",
        Some(owner),
        session_key,
        &ProviderKind::Claude,
        7,
        true,
    )
    .await
}

fn enqueued_id(outcome: OutboxEnqueueOutcome) -> i64 {
    let OutboxEnqueueOutcome::Enqueued { id } = outcome else {
        panic!("expected enqueued outcome, got {outcome:?}")
    };
    id
}

#[tokio::test]
async fn durable_active_statuses_return_existing_id_and_terminal_statuses_retry_pg() {
    let Some((_pg_db, pool)) = durable_test_pool("agentdesk_headless_durable_statuses").await
    else {
        return;
    };
    let predicate: String = sqlx::query_scalar("SELECT pg_get_expr(i.indpred, i.indrelid) FROM pg_index i JOIN pg_class c ON c.oid=i.indexrelid WHERE c.relname='uq_message_outbox_active_dedupe_key'").fetch_one(&pool).await.unwrap();
    assert!(
        predicate.contains("status <> ALL")
            && predicate.contains("failed")
            && predicate.contains("cancelled")
    );
    for (index, status) in ["pending", "processing", "held", "sent"]
        .into_iter()
        .enumerate()
    {
        let owner = 100 + index as u64;
        let id = enqueued_id(durable_enqueue(&pool, "answer", owner, Some("session")).await);
        sqlx::query("UPDATE message_outbox SET status=$1 WHERE id=$2")
            .bind(status)
            .bind(id)
            .execute(&pool)
            .await
            .expect("set active status");
        assert_eq!(
            durable_enqueue(&pool, "changed answer", owner, Some("session")).await,
            OutboxEnqueueOutcome::Enqueued { id },
            "active {status} row must be the durable handoff"
        );
    }
    for (index, status) in ["failed", "cancelled"].into_iter().enumerate() {
        let owner = 200 + index as u64;
        let id = enqueued_id(durable_enqueue(&pool, "answer", owner, Some("session")).await);
        sqlx::query(
            "UPDATE message_outbox
             SET status=$1,
                 cancelled_at=CASE WHEN $1='cancelled' THEN NOW() ELSE cancelled_at END,
                 cancel_reason=CASE WHEN $1='cancelled' THEN 'issue-5191-test' ELSE cancel_reason END
             WHERE id=$2",
        )
        .bind(status)
        .bind(id)
        .execute(&pool)
        .await
        .expect("set terminal status");
        assert!(matches!(
            durable_enqueue(&pool, "changed answer", owner, Some("session")).await,
            OutboxEnqueueOutcome::Enqueued { id: fresh } if fresh != id
        ));
    }
}

#[tokio::test]
async fn durable_concurrent_duplicates_converge_on_one_active_row_pg() {
    let Some((_pg_db, pool)) = durable_test_pool("agentdesk_headless_durable_concurrent").await
    else {
        return;
    };
    let (left, right) = tokio::join!(
        durable_enqueue(&pool, "left rendering", 5191, Some("session")),
        durable_enqueue(&pool, "right rendering", 5191, Some("session")),
    );
    assert_eq!(left, right);
}

#[tokio::test]
async fn output_origin_delayed_producer_consumer_restore_and_old_format_pg() {
    use crate::server::outbox_worker::{drain_message_outbox_once, origin_fixture::Discord};
    use crate::services::cluster::intake_router_hook::owner_record::output::{
        self,
        tests::{fixture, revoke},
    };
    let (_db, pool, origin) = fixture("72280700").await;
    let artifact =
        output::source_artifact(Some(&pool), "claude", "72280700", "90001", None, "answer")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(artifact, origin.seal("answer"));
    let message = crate::services::message_outbox::OutboxMessage {
        target: "channel:72280700",
        content: "answer",
        bot: "notify",
        source: "headless_turn",
        reason_code: Some("headless.delivery"),
        session_key: None,
    };
    let id = match enqueue_headless_outbox(
        &pool,
        message,
        Some(MessageId::new(90001)),
        &ProviderKind::Claude,
        1,
        None,
        (Some(&artifact), None, false),
    )
    .await
    .unwrap()
    {
        crate::services::message_outbox::OutboxEnqueueOutcome::Enqueued { id } => id,
        other => panic!("real producer must enqueue: {other:?}"),
    };
    let stored: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT output_origin FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        stored,
        Some(serde_json::to_value(&artifact).unwrap()),
        "the first insert must durably carry the original stamp"
    );
    let mock = Discord::new().await;
    let registry = mock.registry().await;
    let pool = Arc::new(pool);
    assert_eq!(
        drain_message_outbox_once(&pool, &registry, "origin-consumer").await,
        1
    );
    let status: String = sqlx::query_scalar("SELECT status FROM message_outbox WHERE id=$1")
        .bind(id)
        .fetch_one(pool.as_ref())
        .await
        .unwrap();
    assert_eq!(status, "sent");
    assert_eq!(mock.posts().len(), 1);
    revoke(&pool, &origin).await;
    for stamp in [
        stored,
        None,
        Some(serde_json::json!({"old":"unrecognized"})),
    ] {
        sqlx::query("UPDATE message_outbox SET status='pending',output_origin=$2,claimed_at=NULL,claim_owner=NULL,next_attempt_at=NULL WHERE id=$1")
            .bind(id).bind(stamp).execute(pool.as_ref()).await.unwrap();
        assert_eq!(
            drain_message_outbox_once(&pool, &registry, "restored-consumer").await,
            1
        );
        let status: String = sqlx::query_scalar("SELECT status FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(pool.as_ref())
            .await
            .unwrap();
        assert_eq!(
            status, "held",
            "revoked, legacy, or malformed artifacts remain held"
        );
        assert_eq!(
            mock.posts().len(),
            1,
            "restoring old output must not emit another POST"
        );
    }
    sqlx::query("UPDATE message_outbox SET status='pending',claimed_at=NULL,claim_owner=NULL,next_attempt_at=NULL WHERE id=$1").bind(id).execute(pool.as_ref()).await.unwrap();
    sqlx::query("ALTER TABLE message_outbox RENAME COLUMN output_origin TO unavailable_origin")
        .execute(pool.as_ref())
        .await
        .unwrap();
    assert_eq!(
        drain_message_outbox_once(&pool, &registry, "lookup-error-consumer").await,
        1
    );
    assert_eq!(
        mock.posts().len(),
        1,
        "PG stamp read error must emit zero raw effects"
    );
    let status: String = sqlx::query_scalar("SELECT status FROM message_outbox WHERE id=$1")
        .bind(id)
        .fetch_one(pool.as_ref())
        .await
        .unwrap();
    assert_ne!(status, "sent");
    sqlx::query("ALTER TABLE message_outbox RENAME COLUMN unavailable_origin TO output_origin")
        .execute(pool.as_ref())
        .await
        .unwrap();
    // The explicit rollout branch must also keep its existing dedupe authority and original stamp.
    let result = enqueue_headless_outbox_with_origin(
        &pool,
        message,
        Some(MessageId::new(90001)),
        &ProviderKind::Claude,
        2,
        None,
        (true, Some(&artifact), None, false),
    )
    .await
    .unwrap();
    let id = match result {
        crate::services::message_outbox::OutboxEnqueueOutcome::Enqueued { id } => id,
        other => panic!("{other:?}"),
    };
    let saved: serde_json::Value =
        sqlx::query_scalar("SELECT output_origin FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(pool.as_ref())
            .await
            .unwrap();
    assert_eq!(saved, serde_json::to_value(&artifact).unwrap());
    let changed_message = crate::services::message_outbox::OutboxMessage {
        content: "changed answer",
        ..message
    };
    let changed_artifact = origin.seal(changed_message.content);
    let reused = enqueue_headless_outbox_with_origin(
        &pool,
        changed_message,
        Some(MessageId::new(90001)),
        &ProviderKind::Claude,
        2,
        None,
        (true, Some(&changed_artifact), None, false),
    )
    .await
    .unwrap();
    assert_eq!(
        reused,
        crate::services::message_outbox::OutboxEnqueueOutcome::Enqueued { id }
    );
    let stored: (String, serde_json::Value) =
        sqlx::query_as("SELECT content,output_origin FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(pool.as_ref())
            .await
            .unwrap();
    assert_eq!(stored, (message.content.to_string(), saved));
    let mut wrong = serde_json::to_value(&artifact).unwrap();
    wrong["origin"]["nonce"] = serde_json::json!("different-episode");
    let wrong: output::Artifact = serde_json::from_value(wrong).unwrap();
    assert!(
        enqueue_headless_outbox_with_origin(
            &pool,
            message,
            Some(MessageId::new(90001)),
            &ProviderKind::Claude,
            2,
            None,
            (true, Some(&wrong), None, false),
        )
        .await
        .is_err()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn scheduled_routine_final_respects_secretary_quiet_hours_pg() {
    use crate::domain::bot_role::UtilityBotRole;
    use crate::server::outbox_worker::{drain_message_outbox_once, origin_fixture::Discord};
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, ProcessBackend};
    use crate::services::discord::outbound::notification_policy as policy;
    use crate::services::discord::routine_presentation::RoutinePresentation;
    use crate::services::discord::shared_state::test_rest;
    use crate::services::discord::turn_bridge::enqueue_headless_turn_row_for_test;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use adk_engine::services::routines::store::{NewRoutine, RoutineStore};
    use chrono::{Duration, FixedOffset, TimeZone, Utc};
    use serde_json::json;

    let (_db, pool) = durable_test_pool("adk_scheduled_routine_final")
        .await
        .unwrap();
    let pool = Arc::new(pool);
    let store = RoutineStore::new_with_timezone_and_checkpoint_limit(
        pool.clone(),
        "Asia/Seoul",
        256 * 1024,
    );
    let pg =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some((*pool).clone()));
    let direct = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    let secretary = 72280700;
    let thread = 72280702;
    let mut config = crate::config::Config::default();
    config.discord.secretary_channels = vec![secretary.to_string()];
    let discord = Discord::for_channels(&[secretary, thread]).await;
    let registry = discord.registry().await;
    let _rest = test_rest::install(
        registry
            .utility_bot_http_clone(UtilityBotRole::Notify)
            .await
            .unwrap(),
    );
    let kst = FixedOffset::east_opt(9 * 3600).unwrap();
    let scheduled = Some((true, true));
    let manual = Some((false, true));
    let unrelated = Some((true, false));
    let routine = Some("routine");
    let quiet = (secretary, 23, 0, ProcessBackend);
    let before_six = (secretary, 5, 59, ClaudeTui);
    let at_six = (secretary, 6, 0, ProcessBackend);
    let routine_thread = (thread, 23, 0, ClaudeTui);
    let cases = [
        ("scheduled at 23:00", routine, scheduled, quiet, true),
        (
            "scheduled tmux at 05:59",
            routine,
            scheduled,
            before_six,
            true,
        ),
        ("scheduled at 06:00", routine, scheduled, at_six, false),
        (
            "scheduled in a thread",
            routine,
            scheduled,
            routine_thread,
            false,
        ),
        ("manual run-now", routine, manual, quiet, false),
        ("human answer", Some("discord"), None, quiet, false),
        ("wake-watch", Some("system"), None, quiet, false),
        (
            "routine metadata for another turn",
            routine,
            unrelated,
            quiet,
            false,
        ),
        ("legacy answer", None, None, quiet, false),
    ];

    for (index, (body, source, claim, (channel, hour, minute, runtime), silent)) in
        cases.into_iter().enumerate()
    {
        let mut state = test_inflight_state();
        state.channel_id = channel;
        state.user_msg_id += index as u64;
        state.runtime_kind = Some(runtime);
        state.runtime_kind_unknown_on_disk = false;
        state.delivery_bot = Some(UtilityBotRole::Notify.alias().into());
        state.turn_nonce = Some(format!("quiet-hours-{index}"));
        let turn_id = format!("discord:{channel}:{}", state.user_msg_id);
        let metadata = if let Some((due, owns_turn)) = claim {
            let routine = store
                .attach_routine(NewRoutine {
                    agent_id: None,
                    fallback_agent_id: None,
                    max_retries: None,
                    script_ref: "fixture.js".into(),
                    name: body.into(),
                    status: None,
                    execution_strategy: "fresh".into(),
                    schedule: None,
                    next_due_at: due.then(|| Utc::now() - Duration::minutes(1)),
                    checkpoint: None,
                    discord_thread_id: (channel == thread).then(|| thread.to_string()),
                    timeout_secs: None,
                })
                .await
                .unwrap();
            let run = if due {
                store.claim_due_runs(1).await.unwrap().pop().unwrap()
            } else {
                store.claim_run_now(&routine.id).await.unwrap().unwrap()
            };
            let owner_id = state.user_msg_id + u64::from(!owns_turn) * 100;
            let owned_turn = format!("discord:{channel}:{owner_id}");
            let result = json!({"channel_id": channel.to_string(), "provider": "claude"});
            assert!(
                store
                    .mark_agent_turn_started(
                        &run.run_id,
                        &owned_turn,
                        Some(result),
                        "fixture",
                        "primary",
                    )
                    .await
                    .unwrap()
            );
            Some(json!({
                "routine_id": routine.id,
                "routine_run_id": run.run_id,
                "turn_id": turn_id,
                "parent_channel_id": secretary.to_string(),
            }))
        } else {
            None
        };
        state.routine_presentation =
            RoutinePresentation::at_start(&ProviderKind::Claude, source, false);
        state
            .routine_presentation
            .pin_scheduled_start(Some(&pool), metadata.as_ref(), &turn_id)
            .await;
        let state: InflightTurnState =
            serde_json::from_value(serde_json::to_value(&state).unwrap()).unwrap();
        let id = enqueued_id(enqueue_headless_turn_row_for_test(&pg, &state, None, body).await);
        let at = kst
            .with_ymd_and_hms(2026, 12, 5, hour, minute, 0)
            .unwrap()
            .to_utc();
        let worker = drain_message_outbox_once(&pool, &registry, "quiet-hours-worker");
        assert_eq!(
            await_within(policy::pinned(&config, at, worker), WAIT_CAP).await,
            1
        );
        let status: String = sqlx::query_scalar("SELECT status FROM message_outbox WHERE id = $1")
            .bind(id)
            .fetch_one(pool.as_ref())
            .await
            .unwrap();
        assert_eq!(status, "sent", "{body}");

        let send = enqueue_headless_delivery(assemble_headless_delivery_arguments(
            &state,
            HeadlessDeliveryInputs {
                shared: &direct,
                channel_id: ChannelId::new(channel),
                owning_user_msg_id: Some(MessageId::new(state.user_msg_id)),
                session_key: None,
                provider: &ProviderKind::Claude,
                content: body,
                cancel_token: None,
            },
        ));
        let delivered = await_within(policy::pinned(&config, at, send), WAIT_CAP).await;
        assert!(
            matches!(delivered, HeadlessDeliveryOutcome::Delivered),
            "{body}: {delivered:?}"
        );
        let posts = discord.posts();
        assert_eq!(posts.len(), 2 * (index + 1), "{body}");
        for ((_, request), route) in posts[2 * index..].iter().zip(["outbox", "direct"]) {
            assert_eq!(request["content"], body, "{route}");
            let flags = request["flags"].as_u64().unwrap_or(0);
            let suppression = poise::serenity_prelude::MessageFlags::SUPPRESS_NOTIFICATIONS.bits();
            assert_eq!(flags & suppression != 0, silent, "{body} via {route}");
        }
    }
}
