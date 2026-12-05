use crate::services::discord::SharedData;
use crate::services::discord::inflight::InflightTurnState;
#[cfg(unix)]
use crate::services::discord::turn_bridge::headless_delivery::enqueue_headless_turn_row_for_test;
use crate::services::discord::turn_bridge::headless_delivery::outcome::HeadlessDeliveryOutcome;
use crate::services::discord::turn_bridge::headless_delivery::{
    HeadlessDeliveryArguments, HeadlessDeliveryInputs, assemble_headless_delivery_arguments,
    durable_outbox, enqueue_headless_delivery, headless_direct_fallback_prefers_notify_http,
    test_inflight_state,
};
use crate::services::message_outbox::{OutboxEnqueueOutcome, OutboxMessage};
use crate::services::provider::{CancelToken, ProviderKind};
use poise::serenity_prelude::{ChannelId, MessageId};
use std::sync::Arc;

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

/// The direct (non-outbox) fallback keeps its notify-http preference only
/// for a caller-supplied identity, so routine fallback behaviour is
/// unchanged while a user turn answer falls through to this runtime's own
/// provider http.
#[test]
fn direct_fallback_notify_http_preference_is_caller_supplied_only() {
    assert!(headless_direct_fallback_prefers_notify_http(Some("notify")));
    assert!(headless_direct_fallback_prefers_notify_http(Some("dm")));
    assert!(!headless_direct_fallback_prefers_notify_http(None));
    assert!(!headless_direct_fallback_prefers_notify_http(Some("   ")));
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

#[tokio::test]
async fn absent_outbox_pool_reaches_cancel_check_and_suppresses_direct_fallback() {
    let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    assert!(
        shared.pg_pool.is_none(),
        "fixture must exercise the absent-pool arm"
    );
    let state = test_inflight_state();
    let provider = ProviderKind::Claude;
    let cancel_token = CancelToken::new();
    cancel_token
        .cancelled
        .store(true, std::sync::atomic::Ordering::Relaxed);

    let outcome = enqueue_headless_delivery(test_delivery_arguments(
        &shared,
        &state,
        &provider,
        "answer",
        Some(&cancel_token),
    ))
    .await;

    assert_eq!(outcome, HeadlessDeliveryOutcome::Cancelled);
}

#[tokio::test]
async fn durable_exact_path_observes_cancellation_before_database_work() {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgresql://127.0.0.1:1/agentdesk_durable_cancel_must_not_connect")
        .expect("lazy postgres pool");
    let cancel_token = CancelToken::new();
    cancel_token.publish_cancel("issue-5191-durable-test");
    let outcome = durable_outbox::enqueue_headless_outbox_with_rollout(
        &pool,
        OutboxMessage {
            target: "channel:5191",
            content: "answer",
            bot: "claude",
            source: "headless_turn",
            reason_code: Some("headless.delivery"),
            session_key: Some("session"),
        },
        Some(MessageId::new(8)),
        &ProviderKind::Claude,
        7,
        Some(&cancel_token),
        (true, None),
    )
    .await
    .expect("pre-cancelled durable enqueue must not touch postgres");
    assert_eq!(outcome, OutboxEnqueueOutcome::Cancelled);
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

#[cfg(unix)]
#[tokio::test]
async fn scheduled_routine_final_respects_secretary_quiet_hours_pg() {
    use crate::services::discord::outbound::notification_policy as policy;
    use crate::services::discord::outbound::post_serenity_message_with_nonce;
    use crate::services::discord::outbound::raw_output::test_support as rest;
    use crate::services::discord::routine_presentation::RoutinePresentation;
    use crate::services::discord::shared_state::test_rest;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use adk_engine::services::routines::store::{NewRoutine, RoutineStore};
    use chrono::{Duration, FixedOffset, TimeZone, Utc};
    use serde_json::{Value, json};

    let (_db, pool) = durable_test_pool("adk_scheduled_routine_final")
        .await
        .expect("scheduled routine delivery requires an isolated PostgreSQL database");
    let store = RoutineStore::new_with_timezone_and_checkpoint_limit(
        Arc::new(pool.clone()),
        "Asia/Seoul",
        256 * 1024,
    );
    let pg = crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let direct = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    let secretary = rest::CHANNEL;
    let mut config = crate::config::Config::default();
    config.discord.secretary_channels = vec![secretary.to_string()];
    let kst = FixedOffset::east_opt(9 * 3600).unwrap();
    let routine = Some("routine");
    let due = Some(true);
    let quiet = (23, 0);
    let cases = [
        ("scheduled at 23:00", secretary, quiet, routine, due, 4096),
        ("scheduled at 05:59", secretary, (5, 59), routine, due, 4096),
        ("scheduled at 06:00", secretary, (6, 0), routine, due, 0),
        ("other channel", secretary + 1, quiet, routine, due, 0),
        ("human question", secretary, quiet, Some("discord"), None, 0),
        ("wake-watch", secretary, quiet, Some("system"), None, 0),
        ("manual run-now", secretary, quiet, routine, Some(false), 0),
        (
            "unverified routine label",
            secretary,
            quiet,
            routine,
            None,
            0,
        ),
        ("legacy turn", secretary, quiet, None, None, 0),
    ];
    let mock = rest::Mock::start((0..cases.len() * 2).map(|_| rest::message(901)).collect()).await;
    let http = Arc::new(rest::client(&mock));
    let _rest = test_rest::install(http.clone());

    for (index, (label, channel, (hour, minute), source, scheduled, expected)) in
        cases.into_iter().enumerate()
    {
        let mut state = test_inflight_state();
        state.channel_id = channel;
        state.user_msg_id += index as u64;
        let turn_id = format!("discord:{channel}:{}", state.user_msg_id);
        state.turn_nonce = Some(format!("turn-{index}"));
        state.routine_presentation =
            RoutinePresentation::at_start(&ProviderKind::Claude, source, false);
        let mut metadata = json!({"routine_id": "unknown", "routine_run_id": "unknown", "turn_id": turn_id, "parent_channel_id": secretary.to_string()});
        if label == "wake-watch" {
            metadata = json!({"wake_watch": {}});
        }
        if let Some(scheduled) = scheduled {
            let routine = store
                .attach_routine(NewRoutine {
                    agent_id: None,
                    fallback_agent_id: None,
                    max_retries: None,
                    script_ref: "fixture.js".into(),
                    name: label.into(),
                    status: None,
                    execution_strategy: "fresh".into(),
                    schedule: None,
                    next_due_at: scheduled.then(|| Utc::now() - Duration::minutes(1)),
                    checkpoint: None,
                    discord_thread_id: None,
                    timeout_secs: None,
                })
                .await
                .unwrap();
            let run = if scheduled {
                store.claim_due_runs(1).await.unwrap().pop().unwrap()
            } else {
                store.claim_run_now(&routine.id).await.unwrap().unwrap()
            };
            let result = json!({"channel_id": channel.to_string(), "provider": "claude"});
            assert!(
                store
                    .mark_agent_turn_started(
                        &run.run_id,
                        &turn_id,
                        Some(result),
                        "fixture",
                        "primary"
                    )
                    .await
                    .unwrap()
            );
            metadata["routine_id"] = json!(routine.id);
            metadata["routine_run_id"] = json!(run.run_id);
        }
        state
            .routine_presentation
            .pin_scheduled_start(Some(&pool), Some(&metadata), &turn_id)
            .await;
        let state = serde_json::to_value(&state).unwrap();
        let state: InflightTurnState = serde_json::from_value(state).unwrap();
        let row_id =
            enqueued_id(enqueue_headless_turn_row_for_test(&pg, &state, None, label).await);
        let (target, stored_source, reason, content, nonce): (String, String, Option<String>, String, Option<String>) =
            sqlx::query_as("SELECT target,source,reason_code,content,producer_turn_nonce FROM message_outbox WHERE id=$1")
                .bind(row_id).fetch_one(&pool).await.unwrap();
        assert_eq!(stored_source, "headless_turn");
        assert_eq!(nonce, state.turn_nonce);
        let target: u64 = target.strip_prefix("channel:").unwrap().parse().unwrap();
        let at = kst
            .with_ymd_and_hms(2026, 12, 5, hour, minute, 0)
            .unwrap()
            .to_utc();
        let nonce = row_id.to_string();
        let send = policy::pinned(
            &config,
            at,
            policy::outbox_scoped(
                &stored_source,
                reason.as_deref(),
                post_serenity_message_with_nonce(
                    &http,
                    &pg,
                    ChannelId::new(target),
                    &content,
                    None,
                    &nonce,
                    false,
                ),
            ),
        );
        await_within(send, WAIT_CAP).await.unwrap();
        let arguments = assemble_headless_delivery_arguments(
            &state,
            HeadlessDeliveryInputs {
                shared: &direct,
                channel_id: ChannelId::new(channel),
                owning_user_msg_id: None,
                session_key: None,
                provider: &ProviderKind::Claude,
                content: label,
                cancel_token: None,
            },
        );
        let send = policy::pinned(&config, at, enqueue_headless_delivery(arguments));
        let outcome = await_within(send, WAIT_CAP).await;
        assert!(
            matches!(outcome, HeadlessDeliveryOutcome::Delivered),
            "{label}"
        );
        let posts = mock.requests();
        assert_eq!(posts.len(), 2 * (index + 1), "{label}");
        for ((path, body), route) in posts[index * 2..].iter().zip(["outbox", "direct"]) {
            assert!(
                path.ends_with(&format!("/api/v10/channels/{channel}/messages")),
                "{label} {route}: {path}"
            );
            let body: Value = serde_json::from_slice(body).unwrap();
            assert_eq!(
                body["flags"].as_u64().unwrap_or(0),
                expected,
                "{label} {route}"
            );
        }
    }
}

#[tokio::test]
async fn durable_exact_identity_is_content_free_and_owner_sensitive_pg() {
    let Some((_pg_db, pool)) = durable_test_pool("agentdesk_headless_durable_identity").await
    else {
        return;
    };
    let id = enqueued_id(durable_enqueue(&pool, "first rendering", 8, Some(" session ")).await);
    assert_eq!(
        durable_enqueue(&pool, "different rendering", 8, Some(" session ")).await,
        OutboxEnqueueOutcome::Enqueued { id },
        "rendered content must not change exact identity"
    );
    assert!(matches!(
        durable_enqueue(&pool, "first rendering", 9, Some(" session ")).await,
        OutboxEnqueueOutcome::Enqueued { id: other } if other != id
    ));
    assert_eq!(
        durable_enqueue(&pool, "first rendering", 8, Some("session")).await,
        OutboxEnqueueOutcome::Enqueued { id },
        "session routing bytes are preserved but are not a replacement for the required identity tuple"
    );
    let stored_session: String =
        sqlx::query_scalar("SELECT session_key FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("read stored session routing key");
    assert_eq!(stored_session, " session ");
    let (stored_content, finite_expiry): (String, bool) = sqlx::query_as(
        "SELECT content, dedupe_expires_at IS NOT NULL FROM message_outbox WHERE id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .expect("read conflict-preserved row");
    assert_eq!(stored_content, "first rendering");
    assert!(
        finite_expiry,
        "durable sent rows must remain retention-eligible"
    );
}

/// A durable retry that lands on the exact identity keeps the turn that first queued the row.
#[tokio::test]
async fn durable_exact_conflict_keeps_first_producer_turn_nonce_pg() {
    let Some((_pg_db, pool)) = durable_test_pool("agentdesk_headless_producer_turn").await else {
        return;
    };
    let enqueue = |nonce| {
        durable_outbox::enqueue_headless_outbox_with_rollout(
            &pool,
            OutboxMessage {
                target: "channel:5191",
                content: "answer",
                bot: "claude",
                source: "headless_turn",
                reason_code: Some("headless.delivery"),
                session_key: Some("session"),
            },
            Some(MessageId::new(8)),
            &ProviderKind::Claude,
            7,
            None,
            (true, nonce),
        )
    };
    let id = enqueued_id(enqueue(Some("turn-a")).await.unwrap());
    assert_eq!(
        enqueue(Some("turn-b")).await.unwrap(),
        OutboxEnqueueOutcome::Enqueued { id }
    );
    let stored: Option<String> =
        sqlx::query_scalar("SELECT producer_turn_nonce FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("read producer turn");
    assert_eq!(stored.as_deref(), Some("turn-a"));
}

/// Turns sharing the bridge's session key still name their own turn on every headless row, so a
/// row of one turn never reads as the other's.
#[cfg(unix)]
#[tokio::test]
async fn turns_sharing_a_session_key_keep_their_own_producer_turn_pg() {
    let Some((_pg_db, pool)) = durable_test_pool("agentdesk_headless_shared_session").await else {
        return;
    };
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let mut ids = Vec::new();
    for nonce in ["turn-a", "turn-b"] {
        let mut state = test_inflight_state();
        state.turn_nonce = Some(nonce.to_string());
        let outcome =
            enqueue_headless_turn_row_for_test(&shared, &state, Some("shared-session"), "answer")
                .await;
        ids.push(enqueued_id(outcome));
    }
    let stored: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT producer_turn_nonce FROM message_outbox WHERE id = ANY($1) ORDER BY id",
    )
    .bind(&ids)
    .fetch_all(&pool)
    .await
    .expect("read producer turns");
    assert_eq!(
        stored,
        [Some("turn-a".to_string()), Some("turn-b".to_string())]
    );
}

#[tokio::test]
async fn durable_provider_channel_and_generation_axes_are_distinct_pg() {
    let Some((_pg_db, pool)) = durable_test_pool("agentdesk_headless_durable_tuple_axes").await
    else {
        return;
    };
    let first_id = enqueued_id(durable_enqueue(&pool, "answer", 8, Some("session")).await);
    let variants = [
        ("channel:5191", ProviderKind::Claude, 8),
        ("channel:5191", ProviderKind::Codex, 7),
        ("channel:5192", ProviderKind::Claude, 7),
    ];
    for (target, provider, generation) in variants {
        assert!(matches!(
            durable_enqueue_with(
                &pool, "answer", target, Some(8), Some("session"), &provider, generation, true,
            )
            .await,
            OutboxEnqueueOutcome::Enqueued { id } if id != first_id
        ));
    }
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
async fn durable_existing_sent_row_is_immediately_visible_pg() {
    let Some((_pg_db, pool)) = durable_test_pool("agentdesk_headless_durable_sent_visible").await
    else {
        return;
    };
    let id = enqueued_id(durable_enqueue(&pool, "visible answer", 5192, Some("session")).await);
    sqlx::query("UPDATE message_outbox SET status='sent', sent_at=NOW() WHERE id=$1")
        .bind(id)
        .execute(&pool)
        .await
        .expect("mark durable row sent");
    assert_eq!(
        durable_enqueue(&pool, "re-rendered answer", 5192, Some("session")).await,
        OutboxEnqueueOutcome::Enqueued { id }
    );
    assert_eq!(
        durable_outbox::wait_for_headless_delivery_outbox_visible(
            &pool,
            id,
            std::time::Duration::ZERO,
        )
        .await,
        Ok(())
    );
}

#[tokio::test]
async fn durable_rollout_falls_back_to_ttl_zero_for_off_or_incomplete_identity_pg() {
    let Some((_pg_db, pool)) = durable_test_pool("agentdesk_headless_durable_rollout").await else {
        return;
    };
    let over_bound = "x".repeat(durable_outbox::MAX_HEADLESS_SESSION_ROUTING_KEY_BYTES + 1);
    let unsupported = ProviderKind::Unsupported("issue-5191-test".to_string());
    for (enabled, owner, session, provider, generation) in [
        (false, Some(8), Some("session"), &ProviderKind::Claude, 7),
        (true, None, Some("session"), &ProviderKind::Claude, 7),
        (
            true,
            Some(8),
            Some(over_bound.as_str()),
            &ProviderKind::Claude,
            7,
        ),
        (true, Some(8), Some("session"), &ProviderKind::Claude, 0),
        (true, Some(8), Some("session"), &unsupported, 7),
    ] {
        let enqueue = || {
            durable_enqueue_with(
                &pool,
                "same",
                "channel:5191",
                owner,
                session,
                provider,
                generation,
                enabled,
            )
        };
        assert_ne!(
            enqueue().await,
            enqueue().await,
            "legacy TTL-zero path must not suppress duplicates"
        );
    }
    let missing_session = durable_enqueue_with(
        &pool,
        "same",
        "channel:5191",
        Some(8),
        None,
        &ProviderKind::Claude,
        7,
        true,
    )
    .await;
    assert_eq!(
        missing_session,
        durable_enqueue(&pool, "different", 8, None).await,
        "the required identity tuple remains complete without an optional routing key"
    );
}
