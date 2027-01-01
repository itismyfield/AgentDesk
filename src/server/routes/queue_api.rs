use crate::domain::ids::{ChannelId, MessageId};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Instant;

use super::AppState;
use super::respond::{POOL_UNAVAILABLE, Reply, ok};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::agents::delegation::{FencedTarget, StopFence};
use crate::services::turn_orchestrator::{FENCED_EXECUTION, QueuedCancelTarget};

#[derive(Debug, Default, Deserialize)]
pub struct CancelTurnQuery {
    #[serde(default)]
    pub force: bool,
}

fn resolve_cancel_force(query_force: bool, body: &[u8]) -> bool {
    query_force || serde_json::from_slice::<CancelTurnQuery>(body).is_ok_and(|parsed| parsed.force)
}

#[cfg(test)]
thread_local! { pub(crate) static CANCEL_SERVICE_ENTRIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

fn names_home_stop_envelope(body: &Value) -> bool {
    const FIELDS: [&str; 6] = [
        "v",
        "request_id",
        "expected_holder",
        "home_epoch",
        "intent",
        "surface",
    ];
    FIELDS.iter().any(|key| body.get(*key).is_some())
}

fn forwarded_discord_stop(headers: &HeaderMap, body: &Value, targeted: bool) -> Option<Instant> {
    (body["discord_stop"] == true
        && crate::services::session_forwarding::is_forwarded_request(headers)
        && !targeted
        && body.get("expected_message_id").is_none())
    .then(adk_engine::services::queue::codex_stop_deadline)
}

pub async fn cancel_turn(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(channel_id): Path<String>,
    Query(query): Query<CancelTurnQuery>,
    principal: Option<axum::Extension<crate::api_caller_observability::RequestPrincipal>>,
    body: Bytes,
) -> AppResult<Reply> {
    let parsed = serde_json::from_slice::<Value>(&body).unwrap_or_default();
    if names_home_stop_envelope(&parsed) {
        return Err(
            AppError::bad_request("home stop envelope on a direct cancel")
                .with_context("code", "home_stop_envelope_on_cancel"),
        );
    }
    #[cfg(test)]
    CANCEL_SERVICE_ENTRIES.with(|count| count.set(count.get() + 1));
    let force = resolve_cancel_force(query.force, &body);
    let fence = StopFence::from_body(&body).map_err(AppError::bad_request)?;
    let until = forwarded_discord_stop(&headers, &parsed, force || fence.is_some());
    use crate::services::automation::list::{Automations, LiveInputKind};
    let stopped_input = if until.is_some()
        && principal.is_some_and(|p| {
            p.auth_strength == crate::api_caller_observability::AuthStrength::ServerAdmin
        })
        && let Some(user) = parsed["discord_user"].as_u64().filter(|id| *id != 0)
        && let Ok(channel) = channel_id.parse::<u64>()
        && let Ok(service) = Automations::new(&state)
    {
        service
            .local_inputs(Some(channel))
            .await
            .ok()
            .and_then(|inputs| {
                inputs.into_iter().find(|i| {
                    i.channel_id == channel
                        && i.kind == LiveInputKind::Turn
                        && !i.origins.is_empty()
                })
            })
            .map(|input| (user, input))
    } else {
        None
    };
    let expected = expected_message(parsed)?.or_else(|| {
        stopped_input
            .as_ref()
            .map(|(_, i)| MessageId::new(i.message_id))
    });
    if force && (fence.is_some() || expected.is_some()) {
        return Err(AppError::bad_request("delegation_stop_cannot_force"));
    }
    let settled = match (&fence, expected) {
        (Some(fence), _) => settle_fence(&state, &headers, &channel_id, fence).await?,
        (None, Some(message)) => FenceSettled::Running(message),
        (None, None) => FenceSettled::Unverified,
    };
    let forward_context = crate::services::session_forwarding::ForwardCallerContext::from(&state);
    let service = state.queue_service();
    let cancel = service.cancel_turn(
        state.health_registry.as_ref(),
        &channel_id,
        (force, until),
        &headers,
        &forward_context,
        fence.as_ref(),
    );
    let response = match settled {
        FenceSettled::Cancelled(answer) => answer,
        FenceSettled::Running(execution) => FENCED_EXECUTION.scope(execution, cancel).await?,
        FenceSettled::Unverified => cancel.await?,
    };
    if let Some((user, input)) = stopped_input
        && response["ok"] == true
        && response["already_absent"] != true
        && response["intent"] != "already_recorded"
        && response["delivery"].as_str().is_none_or(|d| d == "sent")
    {
        crate::services::automation::stop::user_stopped(
            state.require_pg_pool()?,
            user,
            &input.origins,
        )
        .await
        .map_err(|e| AppError::database(e.to_string()))?;
    }
    Ok(ok(response))
}

fn expected_message(body: Value) -> AppResult<Option<MessageId>> {
    let Some(raw) = body.get("expected_message_id") else {
        return Ok(None);
    };
    (raw.as_str().and_then(|id| id.parse::<u64>().ok()))
        .filter(|id| *id != 0)
        .map(|id| Some(MessageId::new(id)))
        .ok_or_else(|| AppError::bad_request("invalid_expected_message_id"))
}

enum FenceSettled {
    Cancelled(Value),
    Running(MessageId),
    Unverified,
}

async fn settle_fence(
    state: &AppState,
    headers: &HeaderMap,
    channel_id: &str,
    fence: &StopFence,
) -> AppResult<FenceSettled> {
    use crate::services::session_forwarding::{is_forwarded_request, load_cancel_turn_session};

    let refused = |(status, code): (u16, &'static str)| {
        let status = StatusCode::from_u16(status).unwrap_or(StatusCode::CONFLICT);
        AppError::new(status, ErrorCode::Queue, code).with_context("channel_id", channel_id)
    };
    let pool = (state.pg_pool.as_ref()).ok_or_else(|| refused((503, POOL_UNAVAILABLE)))?;
    let channel = (channel_id.parse::<u64>().ok())
        .filter(|id| *id != 0)
        .ok_or_else(|| refused((400, "invalid_channel_id")))?;
    let session = load_cancel_turn_session(pool, channel_id).await?;
    let owner = session.and_then(|session| session.execution_node);
    let remote = owner.is_some_and(|owner| {
        (state.cluster_instance_id.as_deref()).is_some_and(|local| local.trim() != owner.trim())
    });
    if remote && !is_forwarded_request(headers) {
        return Ok(FenceSettled::Unverified);
    }
    let running = |message_id| FenceSettled::Running(MessageId::new(message_id));
    if let FencedTarget::Running { message_id } =
        fence.target(pool, channel).await.map_err(refused)?
    {
        return Ok(running(message_id));
    }
    let registry = (state.health_registry.as_ref())
        .ok_or_else(|| refused((503, "health registry unavailable in this runtime")))?;
    let origin = QueuedCancelTarget::Origin(fence.delegation_origin_id.trim().to_string());
    let report = registry
        .cancel_waiting_inputs(ChannelId::new(channel), None, Some(origin))
        .await
        .map_err(|_| refused((409, "delegation_queue_unavailable")))?;
    if report.removed_count > 0 {
        return Ok(FenceSettled::Cancelled(json!({
            "ok": true,
            "channel_id": channel_id,
            "turn_status": "cancelled_before_start",
            "delegation_origin_id": fence.delegation_origin_id,
            "queued_remaining": report.remaining,
        })));
    }
    if let Some(error) = report.error {
        tracing::warn!(channel_id, %error, "queued delegation cancel is unconfirmed");
        return Err(refused((503, "delegation_queue_unconfirmed")));
    }
    match fence.target(pool, channel).await.map_err(refused)? {
        FencedTarget::Running { message_id } => Ok(running(message_id)),
        FencedTarget::Waiting => Err(refused((409, "delegation_start_in_progress"))),
    }
}

pub async fn get_watcher_state(
    State(state): State<AppState>,
    Path(channel_id): Path<String>,
) -> AppResult<Reply> {
    let channel_num: u64 = channel_id
        .parse()
        .map_err(|_| AppError::bad_request("channel_id must be a numeric Discord channel ID"))?;

    let registry = state.health_registry.as_ref().ok_or_else(|| {
        AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Config,
            "health registry unavailable in this runtime",
        )
    })?;

    let Some(snapshot) = registry.snapshot_watcher_state(channel_num).await else {
        let error = "no watcher, relay-coord, or inflight state for this channel";
        let body = json!({"error": error, "channel_id": channel_id});
        return Ok((StatusCode::NOT_FOUND, Json(body)));
    };
    let body = serde_json::to_value(&snapshot)
        .unwrap_or_else(|_| json!({"error": "failed to serialize watcher snapshot"}));
    Ok(ok(body))
}

#[cfg(test)]
mod cancel_queue_preserve_pg_tests {
    use std::sync::Arc;

    use crate::domain::ids::ChannelId;
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Method, Request, StatusCode, header},
    };
    use serde_json::Value;
    use tower::ServiceExt;

    use super::super::domains;
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::domain::provider::ProviderKind;
    use crate::server::routes::api_transport_tests::pg_route_state;
    use crate::services::turn_orchestrator::{ChannelMailboxRegistry, QueuePersistenceContext};

    const AUTH_TOKEN: &str = "cancel-queue-preserve-test-token";
    const QUEUED_TEXT: &str = "the instruction #5176 threw away";

    #[test]
    fn only_forwarded_discord_stops_start_a_local_command_deadline() {
        use super::{HeaderMap, forwarded_discord_stop};
        use serde_json::json;
        let mut headers = HeaderMap::new();
        let stop = json!({"discord_stop": true});
        assert!(forwarded_discord_stop(&headers, &stop, false).is_none());
        headers.insert("x-agentdesk-forwarded-by", "sender".parse().unwrap());
        let now = std::time::Instant::now();
        let end = forwarded_discord_stop(&headers, &stop, false).unwrap();
        assert!(end >= now + std::time::Duration::from_secs(4));
        assert!(forwarded_discord_stop(&headers, &stop, true).is_none());
        for other in [
            json!({}),
            json!({"discord_stop": false}),
            json!({"discord_stop_ms": i64::MAX}),
            json!({"discord_stop": true, "expected_message_id": "7"}),
        ] {
            assert!(forwarded_discord_stop(&headers, &other, false).is_none());
        }
    }

    async fn registered_app(
        pool: &sqlx::PgPool,
        shared: &Arc<crate::services::chat::SharedData>,
    ) -> Router {
        let registry = crate::services::chat::outbound::registry::new_registry();
        registry.register("claude".into(), shared.clone()).await;
        let mut state = pg_route_state(pool.clone(), Some(AUTH_TOKEN));
        state.health_registry = Some(Arc::new(registry));
        domains::runtime::router(state.clone()).with_state(state)
    }

    #[tokio::test]
    async fn queue_truth_cancel_observation_rows_pg() {
        use crate::services::chat::runtime_store;
        for (i, row) in ["dead", "drop", "unsupported", "corrupt"]
            .into_iter()
            .enumerate()
        {
            let _root = crate::config::TestRuntimeRootGuard::new();
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            let channel = ChannelId::new(6038750 + i as u64);
            seed_cancel_target(&pool, channel.get()).await;
            let shared =
                crate::services::chat::host_teardown_fixture_test_host::shared_on(&pool).await;
            let (mailboxes, token) = shared.queue_fixture_parts();
            let handle = mailboxes.handle(channel);
            let path = runtime_store::discord_pending_queue_root()
                .unwrap()
                .join("claude")
                .join(token)
                .join(format!("{}.json", channel.get()));
            if row == "dead" {
                mailboxes.insert_unreachable_for_test(channel);
            } else if row == "drop" {
                mailboxes.insert_reply_dropping_for_test(channel);
            } else {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                if row == "unsupported" {
                    std::fs::write(&path, b"[]").unwrap();
                } else {
                    std::fs::create_dir(&path).unwrap();
                }
            }
            let app = registered_app(&pool, &shared).await;
            let (status, body) = post_cancel(
                &app,
                channel.get(),
                matches!(row, "unsupported" | "corrupt"),
            )
            .await;
            if row == "drop" {
                assert_eq!(status, StatusCode::CONFLICT, "{row}: {body}");
                assert_cancel_target_status(&pool, channel.get(), "turn_active").await;
            } else {
                assert_eq!(status, StatusCode::OK, "{row}: {body}");
                assert_explicit_null(&body, "queue_loss_recorded");
                assert_explicit_null(&body, "queued_remaining");
                if row == "dead" {
                    assert_cancel_target_status(&pool, channel.get(), "disconnected").await;
                }
            }
            assert!(
                dead_letter_row(&pool, channel.get()).await.is_none(),
                "{row}"
            );
            if row == "unsupported" {
                assert_eq!(std::fs::read(&path).unwrap(), b"[]");
            }
            if row == "corrupt" {
                assert!(path.is_dir());
            }
            drop(handle);
            mailboxes.remove_fixture_for_test(channel);
            pool.close().await;
            db.drop().await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_waiting_delegation_is_cancelled_by_origin_and_never_as_the_active_turn_pg() {
        use crate::services::agents::delegation::{DelegationTerms, handoff_origin, record_target};
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let channel = ChannelId::new(7_340_941);
        let seed = crate::db::agents::insert_agent_channels_for_tests;
        seed(&pool, "requester", Some("7340940"), None).await;
        seed(&pool, "worker", Some(&channel.get().to_string()), None).await;
        let handoff = handoff_origin(&pool, "requester", "worker", true, None, None, None);
        let handoff = handoff.await.unwrap();
        let origin = handoff.delegation.unwrap().origin.id();
        let terms = DelegationTerms::from_request(true, "requester", None, None, None).unwrap();
        let metadata = handoff.metadata;
        record_target(&pool, metadata.as_ref(), channel.get(), &terms, None)
            .await
            .unwrap();

        let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        let (mailboxes, token) = shared.queue_fixture_parts();
        let persistence = QueuePersistenceContext::new(&ProviderKind::Claude, token, None);
        let (path, namespace) =
            crate::services::turn_orchestrator::v2_queue(&persistence, channel).unwrap();
        let handle = mailboxes.handle(channel);
        handle.v2_adopt(path, namespace).await.unwrap();
        let app = registered_app(&pool, &shared).await;
        for (id, context) in [
            (
                41_u64,
                serde_json::json!({"origin": "headless", "metadata": metadata}),
            ),
            (42, serde_json::json!({"origin": "headless"})),
        ] {
            let item = serde_json::from_value(serde_json::json!({"author_id": 1,
                "message_id": id, "source_message_ids": [id], "channel_id": channel.get(),
                "queued_generation": 5, "text": format!("input {id}")}))
            .unwrap();
            let ticket = format!("t-{id}");
            let admitted = handle.v2_admit_ticket_with_context(item, ticket, context);
            admitted.await.unwrap();
            if id == 41 {
                let request = Request::builder()
                    .uri(format!("/channels/{}/queued-inputs", channel.get()))
                    .header(header::AUTHORIZATION, format!("Bearer {AUTH_TOKEN}"))
                    .body(Body::empty())
                    .unwrap();
                let response = app.clone().oneshot(request).await.unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(body["count"], 1, "{body}");
                assert_eq!(body["inputs"][0]["message_id"], id.to_string());
            }
        }
        let fence = serde_json::json!({"requester_agent_id": "requester",
            "delegation_origin_id": origin});
        let stop = || async {
            let request = Request::builder()
                .method(Method::POST)
                .uri(format!("/turns/{}/cancel", channel.get()))
                .header(header::AUTHORIZATION, format!("Bearer {AUTH_TOKEN}"))
                .body(Body::from(fence.to_string()))
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
            (status, serde_json::from_slice::<Value>(&bytes).unwrap())
        };
        let (status, body) = stop().await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["turn_status"], "cancelled_before_start", "{body}");
        assert_eq!(body["queued_remaining"], 1, "{body}");
        let (status, body) = stop().await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"], "delegation_already_ended", "{body}");
        pool.close().await;
        db.drop().await;
    }

    async fn post_cancel(app: &Router, channel_id: u64, force: bool) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(Method::POST)
            .uri(format!("/turns/{channel_id}/cancel?force={force}"))
            .header(header::AUTHORIZATION, format!("Bearer {AUTH_TOKEN}"))
            .body(Body::empty())
            .expect("build cancel request");
        let response = app
            .clone()
            .oneshot(request)
            .await
            .expect("cancel request completes");
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20)
            .await
            .expect("read cancel body");
        let body = serde_json::from_slice::<Value>(&bytes).unwrap_or_else(|error| {
            let raw = String::from_utf8_lossy(&bytes);
            panic!("cancel body is not JSON ({status}): {error}: {raw}")
        });
        (status, body)
    }

    async fn assert_cancel_target_status(pool: &sqlx::PgPool, channel_id: u64, expected: &str) {
        let status: String =
            sqlx::query_scalar("SELECT status FROM sessions WHERE channel_id = $1")
                .bind(channel_id.to_string())
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(status, expected);
    }

    fn assert_explicit_null(body: &Value, key: &str) {
        assert_eq!(
            body.get(key),
            Some(&Value::Null),
            "`{key}` must be present and null: {body}"
        );
    }

    async fn seed_cancel_target(pool: &sqlx::PgPool, channel_id: u64) {
        let channel = channel_id.to_string();
        sqlx::query("INSERT INTO agents (id, name, discord_channel_cc) VALUES ($1, $1, $2)")
            .bind(format!("agent-{channel_id}"))
            .bind(&channel)
            .execute(pool)
            .await
            .expect("seed agent row");
        sqlx::query(
            "INSERT INTO sessions (
                 channel_id, session_key, agent_id, provider, status, last_heartbeat
             ) VALUES ($1, $2, $3, 'claude', 'turn_active', NOW())",
        )
        .bind(&channel)
        .bind(format!("host:AgentDesk-claude-{channel_id}"))
        .bind(format!("agent-{channel_id}"))
        .execute(pool)
        .await
        .expect("seed session row");
    }

    fn queued_user_message(
        message_id: u64,
        channel: ChannelId,
    ) -> crate::services::turn_orchestrator::PendingQueueItem {
        use crate::services::turn_orchestrator::test_support::queue_item;
        queue_item(channel.get(), message_id, 4242, 5, QUEUED_TEXT)
    }

    async fn seed_queued_message(
        registry: &ChannelMailboxRegistry,
        channel_id: ChannelId,
        message_id: u64,
    ) -> crate::services::turn_orchestrator::ChannelMailboxHandle {
        let handle = registry.handle(channel_id);
        let ctx = QueuePersistenceContext::new(&ProviderKind::Claude, "", None);
        let (path, namespace) =
            crate::services::turn_orchestrator::v2_queue(&ctx, channel_id).unwrap();
        handle.v2_adopt(path, namespace).await.unwrap();
        handle
            .v2_admit_ticket(
                queued_user_message(message_id, channel_id),
                format!("t-{message_id}"),
            )
            .await
            .unwrap();
        assert_eq!(
            handle
                .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.len()))
                .await
                .unwrap(),
            1
        );
        handle
    }

    async fn dead_letter_row(pool: &sqlx::PgPool, channel_id: u64) -> Option<(String, String)> {
        sqlx::query_as(
            "SELECT content, message_id FROM relay_dead_letter
              WHERE kind = 'cancel_queue_discard' AND channel_id = $1",
        )
        .bind(channel_id.to_string())
        .fetch_optional(pool)
        .await
        .expect("query relay_dead_letter")
    }

    #[tokio::test(flavor = "current_thread")]
    async fn force_cancel_dead_letters_the_queued_message_it_purges_pg() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        let channel_id = 5_176_401_u64;
        seed_cancel_target(&pool, channel_id).await;
        let shared = crate::services::chat::host_teardown_fixture_test_host::shared_on(&pool);
        let shared = shared.await;
        let mailboxes = shared.queue_fixture_parts().0;
        let handle = seed_queued_message(mailboxes, ChannelId::new(channel_id), 9_101).await;

        let app = registered_app(&pool, &shared).await;
        let (status, body) = post_cancel(&app, channel_id, true).await;
        assert_eq!(status, StatusCode::OK, "cancel response: {body}");

        assert_eq!(
            body["queue_dead_lettered_message_ids"],
            serde_json::json!(["9101".parse::<u64>().unwrap()]),
            "force cancel must name the purged instruction: {body}"
        );
        assert_eq!(
            body.get("queue_loss_recorded"),
            Some(&Value::Null),
            "recorded captured losses do not prove complete removal coverage: {body}"
        );
        assert!(
            handle
                .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.is_empty()))
                .await
                .unwrap(),
            "force cancel must still purge the mailbox"
        );

        let (content, message_id) = dead_letter_row(&pool, channel_id)
            .await
            .expect("the purged user message must be recoverable from relay_dead_letter");
        assert_eq!(content, QUEUED_TEXT);
        assert_eq!(message_id, "9101");
        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn preserve_cancel_keeps_the_queued_message_and_records_nothing_pg() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        let channel_id = 5_176_402_u64;
        seed_cancel_target(&pool, channel_id).await;
        let shared = crate::services::chat::host_teardown_fixture_test_host::shared_on(&pool);
        let shared = shared.await;
        let mailboxes = shared.queue_fixture_parts().0;
        let handle = seed_queued_message(mailboxes, ChannelId::new(channel_id), 9_102).await;

        let app = registered_app(&pool, &shared).await;
        let (status, body) = post_cancel(&app, channel_id, false).await;
        assert_eq!(status, StatusCode::OK, "cancel response: {body}");

        assert_eq!(body["queue_loss_recorded"], true, "{body}");
        assert_eq!(
            body["queue_dead_lettered_message_ids"],
            serde_json::json!([])
        );
        assert_eq!(
            body["queued_remaining"], 1,
            "the surviving instruction must be reported, not zeroed: {body}"
        );

        let survivors = handle
            .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.clone()))
            .await
            .unwrap();
        assert_eq!(
            survivors.len(),
            1,
            "a preserve cancel must not drop or duplicate the queued instruction"
        );
        assert_eq!(survivors[0].message_id, 9_102);
        assert_eq!(survivors[0].text, QUEUED_TEXT);

        assert!(
            dead_letter_row(&pool, channel_id).await.is_none(),
            "a preserved queue must not be reported as lost"
        );
        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_sessionless_force_cancel_purges_the_owner_queue_and_reports_the_owner_depth_pg() {
        use crate::services::turn_orchestrator::{PendingQueueItem, v2_queue};
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        let channel = ChannelId::new(6_813_760);
        sqlx::query("INSERT INTO agents (id, name, discord_channel_cc) VALUES ($1, $1, $2)")
            .bind("agent-sessionless")
            .bind(channel.get().to_string())
            .execute(&pool)
            .await
            .unwrap();
        let shared = crate::services::chat::host_teardown_fixture_test_host::shared_on(&pool);
        let shared = shared.await;
        let (mailboxes, token) = shared.queue_fixture_parts();
        let handle = mailboxes.handle(channel);
        let owned = QueuePersistenceContext::new(&ProviderKind::Claude, token, None);
        let (path, namespace) = v2_queue(&owned, channel).unwrap();
        handle.v2_adopt(path, namespace).await.unwrap();
        let item: PendingQueueItem = serde_json::from_value(serde_json::json!({"author_id": 7,
            "message_id": 9_760, "channel_id": channel.get(), "source_message_ids": [9_760],
            "queued_generation": 1, "text": QUEUED_TEXT}))
        .unwrap();
        let enqueued = handle.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            owner.enqueue_fixture(&item).map_err(|e| format!("{e:?}"))
        });
        assert_eq!(enqueued.await, Ok(true));
        let app = registered_app(&pool, &shared).await;

        let (status, body) = post_cancel(&app, channel.get(), true).await;
        assert_eq!(status, StatusCode::OK, "cancel response: {body}");
        assert_explicit_null(&body, "session_key");
        assert_explicit_null(&body, "queue_purge_refused_reason");
        assert_eq!(body["queue_purged"], 1, "{body}");
        assert_eq!(
            body["queued_remaining"], 0,
            "the owner's queue was emptied: {body}"
        );
        let mut request = Request::builder().uri("/health/detail");
        request = request.header(header::AUTHORIZATION, format!("Bearer {AUTH_TOKEN}"));
        let mut request = request.body(Body::empty()).unwrap();
        let peer = "127.0.0.1:8791".parse::<std::net::SocketAddr>().unwrap();
        request
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(peer));
        let response = app.clone().oneshot(request).await.unwrap();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let detail: Value = serde_json::from_slice(&bytes).unwrap();
        let rows = detail["mailboxes"].as_array().expect("detail mailboxes");
        let row = rows
            .iter()
            .find(|row| row["channel_id"] == channel.to_string());
        let depth = row.map(|row| &row["queue_depth"]);
        assert_eq!(depth, Some(&body["queued_remaining"]), "{detail}");
        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_sessionless_cancel_reaches_an_agy_queue_bound_only_by_provider_channels_pg() {
        let temp = tempfile::tempdir().expect("runtime root");
        let _root = crate::config::set_agentdesk_root_for_test(temp.path());
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        let agy = ProviderKind::Antigravity;
        let channel = ChannelId::new(9_307_202);
        sqlx::query(
            "INSERT INTO agents (id, name, provider, discord_channel_cc, provider_channels)
             VALUES ('two-ai', 'two-ai', 'claude', '9307201', $1)",
        )
        .bind(serde_json::json!({"claude": "9307201", "antigravity": channel.to_string()}))
        .execute(&pool)
        .await
        .unwrap();
        let shared = crate::services::chat::host_teardown_fixture_test_host::shared_on(&pool);
        let mut shared = shared.await;
        Arc::get_mut(&mut shared).unwrap().provider = agy.clone();
        shared.settings.write().await.provider = agy.clone();
        let (mailboxes, token) = shared.queue_fixture_parts();
        let handle = mailboxes.handle(channel);
        let owned = QueuePersistenceContext::new(&agy, token, None);
        handle.v2_ensure_channel(&owned, channel).await.unwrap();
        handle
            .v2_admit_ticket(queued_user_message(9_761, channel), "t-9761".into())
            .await
            .unwrap();
        let registry = crate::services::chat::outbound::registry::new_registry();
        registry.register(agy.as_str().into(), shared.clone()).await;
        let mut state = pg_route_state(pool.clone(), Some(AUTH_TOKEN));
        state.health_registry = Some(Arc::new(registry));
        let app = domains::runtime::router(state.clone()).with_state(state);

        let (status, body) = post_cancel(&app, channel.get(), true).await;
        pool.close().await;
        pg_db.drop().await;
        assert_eq!(status, StatusCode::OK, "cancel response: {body}");
        assert_eq!(body["queue_purged"], 1, "{body}");
        assert_eq!(body["queued_remaining"], 0, "{body}");
    }
}

#[cfg(test)]
#[path = "queue_api_forwarding_tests.rs"]
pub(crate) mod forwarding_tests;
