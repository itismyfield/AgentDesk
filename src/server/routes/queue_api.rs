use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use poise::serenity_prelude::{ChannelId, MessageId};
use serde::Deserialize;
use serde_json::{Value, json};

use super::AppState;
use super::respond::{POOL_UNAVAILABLE, Reply, ok};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::agents::delegation::{FencedTarget, StopFence};
use crate::services::turn_orchestrator::{FENCED_EXECUTION, QueuedCancelTarget};

// ── POST /api/turns/:channel_id/cancel ──────────────────────────

/// Query parameters for `POST /api/turns/:channel_id/cancel`.
///
/// `force=true` requests the historical hard-kill path: the live turn's tmux
/// session and the entire child PID tree (cargo, claude CLI, …) get SIGKILLed
/// via `kill_pid_tree`. Reserve for explicit recovery — operators reaching
/// for "remove queued message" almost never want this (#1196).
///
/// Default (`force=false`): preserve the live tmux session and watcher; only
/// drain the channel mailbox. Tool subprocesses keep running.
#[derive(Debug, Default, Deserialize)]
pub struct CancelTurnQuery {
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct CancelTurnBody {
    #[serde(default)]
    pub force: bool,
}

/// #3029(C): resolve the effective `force` intent from query + body. The body
/// wins when present and parseable (it's the canonical JSON shape); the query
/// param remains an honored fallback for existing `?force=true` clients. An
/// empty or non-JSON body falls through to the query value, so callers that
/// never sent a body keep working unchanged.
fn resolve_cancel_force(query_force: bool, body: &Bytes) -> bool {
    if body.is_empty() {
        return query_force;
    }
    match serde_json::from_slice::<CancelTurnBody>(body) {
        Ok(parsed) => parsed.force || query_force,
        // Unparseable body: do not silently swallow the request; honor the
        // query fallback so a `?force=true` with a junk body still forces.
        Err(_) => query_force,
    }
}

#[cfg(test)]
thread_local! { pub(crate) static CANCEL_SERVICE_ENTRIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

fn names_home_stop_envelope(body: &[u8]) -> bool {
    const FIELDS: [&str; 6] = [
        "v",
        "request_id",
        "expected_holder",
        "home_epoch",
        "intent",
        "surface",
    ];
    let parsed = serde_json::from_slice::<serde_json::Value>(body).ok();
    let object = parsed.as_ref().and_then(serde_json::Value::as_object);
    object.is_some_and(|object| FIELDS.iter().any(|key| object.contains_key(*key)))
}

/// Cancel the active turn in a channel.
///
/// Default (`force=false`): preserves the live provider session and watcher;
/// drains the channel mailbox. The currently running tool subtree is NOT
/// SIGKILLed — what an operator usually means by "queue 정리".
///
/// `force=true`: tear the tmux session down, SIGKILL the PID tree, clear
/// inflight state. The turn will not complete gracefully; in-flight
/// `cargo`/`claude` subprocesses get terminated. `force` may be supplied either
/// as a query param (`?force=true`) or in the JSON body (`{"force": true}`,
/// #3029); the body wins when both are present.
pub async fn cancel_turn(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(channel_id): Path<String>,
    Query(query): Query<CancelTurnQuery>,
    body: Bytes,
) -> AppResult<Reply> {
    // A home-stop envelope is a holder's request, never a direct cancel: refused before any effect.
    let envelope = names_home_stop_envelope(&body);
    if envelope {
        return Err(
            AppError::bad_request("home stop envelope on a direct cancel")
                .with_context("code", "home_stop_envelope_on_cancel"),
        );
    }
    #[cfg(test)]
    CANCEL_SERVICE_ENTRIES.with(|count| count.set(count.get() + 1));
    let force = resolve_cancel_force(query.force, &body);
    let fence = StopFence::from_body(&body).map_err(AppError::bad_request)?;
    if force && fence.is_some() {
        return Err(AppError::bad_request("delegation_stop_cannot_force"));
    }
    let settled = match &fence {
        Some(fence) => settle_fence(&state, &headers, &channel_id, fence).await?,
        None => FenceSettled::Unverified,
    };
    let forward_context = crate::services::session_forwarding::ForwardCallerContext::from(&state);
    let service = state.queue_service();
    let cancel = service.cancel_turn(
        state.health_registry.as_ref(),
        &channel_id,
        force,
        &headers,
        &forward_context,
        fence.as_ref(),
    );
    let response = match settled {
        FenceSettled::Cancelled(answer) => answer,
        FenceSettled::Running(execution) => FENCED_EXECUTION.scope(execution, cancel).await?,
        FenceSettled::Unverified => cancel.await?,
    };
    Ok(ok(response))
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
    let owner = session.and_then(|session| session.owner_instance_id);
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

// ── GET /api/channels/:id/watcher-state ─────────────────────────

/// #964 / #1133: snapshot the tmux-watcher lifecycle state for a channel.
///
/// Core fields (#964): `{ provider, attached, tmux_session,
/// last_relay_offset, inflight_state_present, last_relay_ts_ms,
/// last_capture_offset, unread_bytes, desynced, reconnect_count,
/// has_pending_queue }`.
///
/// #5071 relay-tail S2: `unread_bytes` is nullable and `null` means UNMEASURED,
/// not `0`. The tail could not be counted against this row's relay frontier (no
/// row `output_path`, a failed stat on it, or a row/watcher tmux mismatch), so
/// an out-of-band consumer that folds `null` to `0` reads an unknown tail as a
/// drained one.
///
/// #1133 enriched read-only diagnostics (omitted when their source is
/// absent): `inflight_started_at`, `inflight_updated_at`,
/// `inflight_user_msg_id`, `inflight_current_msg_id`,
/// `watcher_owner_channel_id`, `tmux_session_alive` (PID check via
/// `tmux has-session`), and `mailbox_active_user_msg_id`. All fields are
/// PII-free scalars so the response is safe for non-privileged operator
/// dashboards.
///
/// Used by operators to diagnose "watcher detached silently while tmux
/// still producing output" incidents and pre-watcher mailbox queueing.
/// `desynced=true` means a live tmux-backed inflight appears orphaned,
/// is owned by another channel, or its capture file diverges from relay
/// telemetry while stale for at least 30 seconds.
///
/// 404 is returned when no watcher, no inflight state, and no mailbox
/// engagement (active turn or queued intervention) is known for the
/// channel across all registered providers.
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

// #3029(C): `resolve_cancel_force` is a pure parser with no DB/runtime
// dependency, so its coverage lives in a plain `#[cfg(test)]` module that runs
// under the default `cargo test` invocation; the older SQLite-only suite was
// removed from the supported Cargo feature set.
#[cfg(test)]
mod cancel_force_tests {
    use super::*;
    use axum::body::Bytes;

    #[test]
    fn body_force_true_is_honored_even_when_query_false() {
        let body = Bytes::from_static(b"{\"force\": true}");
        assert!(
            resolve_cancel_force(false, &body),
            "force in body must be honored (#3029 C): previously dropped to default=false"
        );
        let missing_force = Bytes::from_static(b"{}");
        assert!(resolve_cancel_force(true, &missing_force));
        assert!(!resolve_cancel_force(false, &missing_force));
    }
}

/// #5176 R3 regression: `POST /api/turns/{channel_id}/cancel` must not destroy
/// queued user messages in silence. Driven through the HTTP handler so the
/// capture/preserve wiring is under test, not just the guard helper.
#[cfg(test)]
mod cancel_queue_preserve_pg_tests {

    use std::sync::Arc;
    use std::time::Instant;

    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Method, Request, StatusCode, header},
    };
    use poise::serenity_prelude::{ChannelId, MessageId, UserId};
    use serde_json::Value;
    use tower::ServiceExt;

    use super::super::domains;
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::server::routes::api_transport_tests::pg_route_state;
    use crate::services::provider::ProviderKind;
    use crate::services::turn_orchestrator::{
        ChannelMailboxRegistry, Intervention, InterventionMode, QueuePersistenceContext,
    };

    const AUTH_TOKEN: &str = "cancel-queue-preserve-test-token";
    const QUEUED_TEXT: &str = "the instruction #5176 threw away";

    async fn registered_app(
        pool: &sqlx::PgPool,
        shared: &Arc<crate::services::discord::SharedData>,
    ) -> Router {
        let registry = crate::services::discord::health::HealthRegistry::new();
        registry.register("claude".into(), shared.clone()).await;
        let mut state = pg_route_state(pool.clone(), Some(AUTH_TOKEN));
        state.health_registry = Some(Arc::new(registry));
        domains::runtime::router(state.clone()).with_state(state)
    }

    #[tokio::test]
    async fn queue_truth_cancel_observation_rows_pg() {
        use crate::services::discord::{make_shared_data_for_tests, runtime_store};
        use crate::services::turn_orchestrator::{
            load_channel_pending_queue_for_tests, registry_purge::MailboxRefusal,
            save_channel_queue,
        };
        for (i, row) in [
            "dead",
            "drop",
            "hydrate-drop",
            "hydrate-closed",
            "idle-hydrate-drop",
            "idle-hydrate-closed",
            "purge-empty",
            "purge-queued",
            "rollback",
            "stat",
            "corrupt",
        ]
        .into_iter()
        .enumerate()
        {
            let temp = tempfile::tempdir().unwrap();
            let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            // 6038760.. belongs to turn_cancel_queue_guard's table, so the added row sits apart.
            let channel = ChannelId::new(match row {
                "corrupt" => 6_813_750,
                _ => 6038750 + i as u64,
            });
            seed_cancel_target(&pool, channel.get()).await;
            // A forced cancel through the runtime is kept unless its host guard can read the
            // sessions table, so the forced rows' runtime runs on the test pool.
            let shared = if row.starts_with("purge") || matches!(row, "rollback" | "corrupt") {
                crate::services::discord::host_teardown_fixture_test_host::shared_on(&pool).await
            } else {
                make_shared_data_for_tests()
            };
            let (mailboxes, token) = shared.queue_fixture_parts();
            let handle = mailboxes.handle(channel);
            let provider = ProviderKind::Claude;
            let persistence = QueuePersistenceContext::new(&provider, "other", None);
            if row == "purge-queued" || row == "stat" {
                handle
                    .replace_queue(vec![queued_user_message(42)], persistence)
                    .await;
            }
            let snapshot = handle.snapshot().await;
            let refusal = if row.ends_with("hydrate-closed") {
                MailboxRefusal::Closed
            } else {
                MailboxRefusal::Unreachable
            };
            if row.starts_with("purge") || row.starts_with("idle-hydrate") {
                // Post-judgement queue coverage needs observed idle, not a dropped reply.
                mailboxes.insert_idle_snapshot_for_test(channel, snapshot, refusal);
            } else if row.starts_with("hydrate") {
                mailboxes.insert_snapshot_only_for_test(channel, snapshot, refusal);
            }
            if row == "dead" {
                mailboxes.insert_unreachable_for_test(channel);
            }
            if row == "drop" {
                mailboxes.insert_reply_dropping_for_test(channel);
            }
            if row.contains("hydrate") {
                save_channel_queue(&provider, token, channel, &[queued_user_message(42)], None)
                    .unwrap();
            }
            let parent = runtime_store::discord_pending_queue_root()
                .unwrap()
                .join("claude");
            if row == "stat" {
                std::fs::create_dir_all(&parent).unwrap();
                std::fs::write(parent.join(token), b"not a directory").unwrap();
            }
            if row == "rollback" || row == "corrupt" {
                crate::services::queue::set_pre_purge_hook_for_test(
                    channel,
                    vec![queued_user_message(42)],
                    "tokB",
                );
            }
            // A directory where the purge's own snapshot lives is unreadable, so S2a refuses it.
            let unreadable = parent.join(format!("{}.json", channel.get()));
            if row == "corrupt" {
                std::fs::create_dir_all(&unreadable).unwrap();
            }
            let app = registered_app(&pool, &shared).await;
            let force = row.starts_with("purge") || row == "rollback" || row == "corrupt";
            if row == "rollback" {
                Intervention::source_clock_sample_hook_for_tests(move || {
                    crate::services::turn_orchestrator::test_support::fail_queue_saves(channel, 1);
                });
            }
            let (status, body) = post_cancel(&app, channel.get(), force).await;
            mailboxes.remove_fixture_for_test(channel);
            if row == "drop" || row.starts_with("hydrate") {
                // Mailbox reply loss is unknown, not an observed idle turn.
                assert_eq!(status, StatusCode::CONFLICT, "{row}: {body}");
                assert_eq!(body["code"], "conflict", "{row}: {body}");
                assert_cancel_target_status(&pool, channel.get(), "turn_active").await;
                if row.starts_with("hydrate") {
                    let disk = load_channel_pending_queue_for_tests(&provider, token, channel).0;
                    assert_eq!(
                        disk.iter().map(|x| x.message_id.get()).collect::<Vec<_>>(),
                        [42]
                    );
                }
                assert!(
                    dead_letter_row(&pool, channel.get()).await.is_none(),
                    "{row}"
                );
            } else if row.starts_with("idle-hydrate") {
                assert_eq!(status, StatusCode::OK, "{row}: {body}");
                assert_explicit_null(&body, "queued_remaining");
                assert_eq!(body["queue_disk_present_after"], true, "{row}");
                assert_eq!(body["queue_loss_recorded"], true, "{row}");
                let disk = load_channel_pending_queue_for_tests(&provider, token, channel).0;
                assert_eq!(
                    disk.iter().map(|x| x.message_id.get()).collect::<Vec<_>>(),
                    [42]
                );
            } else {
                assert_eq!(status, StatusCode::OK, "{row}: {body}");
                assert_explicit_null(&body, "queue_loss_recorded");
                if row == "dead" {
                    assert_cancel_target_status(&pool, channel.get(), "disconnected").await;
                }
                if row == "stat" {
                    assert_explicit_null(&body, "queue_disk_present_before");
                } else {
                    if row == "rollback" {
                        assert_eq!(body["queue_purged"], 0);
                    } else {
                        assert_explicit_null(&body, "queue_purged");
                    }
                    if row == "purge-empty" || row == "dead" || row == "corrupt" {
                        assert_explicit_null(&body, "queued_remaining");
                    } else {
                        assert_eq!(
                            body["queued_remaining"], 1,
                            "{row}: depth must be 1, never inferred 0: {body}"
                        );
                    }
                }
                if row == "corrupt" {
                    assert!(unreadable.is_dir(), "{row}");
                }
                if matches!(row, "corrupt" | "rollback") {
                    let ids = |queue: Vec<Intervention>| {
                        queue.iter().map(|x| x.message_id.get()).collect::<Vec<_>>()
                    };
                    if row == "corrupt" {
                        let disk =
                            load_channel_pending_queue_for_tests(&provider, "tokB", channel).0;
                        assert_eq!(ids(disk), [42], "{row}");
                    }
                    assert_eq!(
                        ids(handle.snapshot().await.intervention_queue),
                        [42],
                        "{row}"
                    );
                }
            }
            pool.close().await;
            db.drop().await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_waiting_delegation_is_cancelled_by_origin_and_never_as_the_active_turn_pg() {
        use crate::services::agents::delegation::{DelegationTerms, handoff_origin, record_target};
        let _root = crate::config::TestRuntimeRootGuard::new();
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

        let shared = crate::services::discord::make_shared_data_for_tests();
        let (mailboxes, token) = shared.queue_fixture_parts();
        let persistence = QueuePersistenceContext::new(&ProviderKind::Claude, token, None);
        let (path, namespace) =
            crate::services::turn_orchestrator::v2_queue(&persistence, channel).unwrap();
        let handle = mailboxes.handle(channel);
        handle.v2_adopt(path, namespace).await.unwrap();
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
        }
        let app = registered_app(&pool, &shared).await;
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

    /// A missing key must not pass as `null`: absent and unmeasured are different answers.
    fn assert_explicit_null(body: &Value, key: &str) {
        assert_eq!(
            body.get(key),
            Some(&Value::Null),
            "`{key}` must be present and null: {body}"
        );
    }

    /// An agent that owns the channel plus an active session, so the handler
    /// resolves a cancel target instead of 404-ing.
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

    fn queued_user_message(message_id: u64) -> Intervention {
        Intervention {
            author_id: UserId::new(4_242),
            author_is_bot: false,
            message_id: MessageId::new(message_id),
            queued_generation: crate::services::discord::runtime_store::process_generation(),
            source_message_ids: vec![MessageId::new(message_id)],
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            text: QUEUED_TEXT.to_string(),
            mode: InterventionMode::Soft,
            created_at: Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        }
    }

    /// Publish a live mailbox for `channel_id` holding exactly one queued user
    /// message. Returned handle keeps the actor reachable for the assertions.
    async fn seed_queued_message(
        registry: &ChannelMailboxRegistry,
        channel_id: ChannelId,
        message_id: u64,
    ) -> crate::services::turn_orchestrator::ChannelMailboxHandle {
        let handle = registry.handle(channel_id);
        handle
            .replace_queue(
                vec![queued_user_message(message_id)],
                QueuePersistenceContext::new(&ProviderKind::Claude, "", None),
            )
            .await;
        assert_eq!(
            handle.snapshot().await.intervention_queue.len(),
            1,
            "fixture must really enqueue one user message before the cancel"
        );
        handle
    }

    /// No polling: the response only reports a message as dead-lettered once the
    /// row is committed, so a missing row here is a claim the cancel never kept.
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

    /// `force=true` is a deliberate purge, so the queued instruction does not
    /// come back — but it must leave a durable record instead of vanishing.
    #[tokio::test(flavor = "current_thread")]
    async fn force_cancel_dead_letters_the_queued_message_it_purges_pg() {
        let temp = tempfile::tempdir().expect("runtime root");
        let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        let channel_id = 5_176_401_u64;
        seed_cancel_target(&pool, channel_id).await;
        let shared = crate::services::discord::host_teardown_fixture_test_host::shared_on(&pool);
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
            handle.snapshot().await.intervention_queue.is_empty(),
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

    /// The preserve path must leave a queue it did not touch exactly as it was:
    /// no purge, no duplicate, and no dead-letter noise.
    #[tokio::test(flavor = "current_thread")]
    async fn preserve_cancel_keeps_the_queued_message_and_records_nothing_pg() {
        let temp = tempfile::tempdir().expect("runtime root");
        let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        let channel_id = 5_176_402_u64;
        seed_cancel_target(&pool, channel_id).await;
        let shared = crate::services::discord::host_teardown_fixture_test_host::shared_on(&pool);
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

        let survivors = handle.snapshot().await.intervention_queue;
        assert_eq!(
            survivors.len(),
            1,
            "a preserve cancel must not drop or duplicate the queued instruction"
        );
        assert_eq!(survivors[0].message_id.get(), 9_102);
        assert_eq!(survivors[0].text, QUEUED_TEXT);

        assert!(
            dead_letter_row(&pool, channel_id).await.is_none(),
            "a preserved queue must not be reported as lost"
        );
        pool.close().await;
        pg_db.drop().await;
    }

    /// Recording every captured item proves nothing when the post-cancel queue was never read.
    #[tokio::test(flavor = "current_thread")]
    async fn a_recorded_removal_with_an_unread_post_cancel_queue_reports_no_verdict_pg() {
        use crate::services::turn_cancel_queue_guard::{
            capture_queue_before_cancel, record_queue_loss_after_cancel,
        };
        let temp = tempfile::tempdir().expect("runtime root");
        let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        let channel_id = 6_038_402_u64;
        let registry = ChannelMailboxRegistry::default();
        registry
            .handle(ChannelId::new(channel_id))
            .replace_queue(
                vec![queued_user_message(9_402)],
                QueuePersistenceContext::new(&ProviderKind::Claude, "", None),
            )
            .await;
        let target = crate::services::turn_lifecycle::TurnLifecycleTarget {
            provider: Some(ProviderKind::Claude),
            channel_id: Some(ChannelId::new(channel_id)),
            tmux_name: String::new(),
        };
        let capture = capture_queue_before_cancel(&target).await;
        registry.insert_unreachable_for_test(ChannelId::new(channel_id));

        let loss = record_queue_loss_after_cancel(
            &target,
            &capture,
            Some(&pool),
            crate::services::turn_cancel_queue_guard::CancelRemovalWitness::Preserve {
                disk_lost: Some(false),
            },
            "test_cancel",
        )
        .await;
        assert_eq!(loss.dead_lettered_message_ids, vec![9_402]);
        assert!(dead_letter_row(&pool, channel_id).await.is_some());
        assert_eq!(loss.loss_recorded(), None, "{loss:?}");
        pool.close().await;
        pg_db.drop().await;
    }

    /// A forced cancel with no session row names no owner queue file, so the V2 owner refuses its
    /// purge: the reply names why and counts the owner's queue, the depth health detail reports.
    #[tokio::test(flavor = "current_thread")]
    async fn a_sessionless_force_cancel_purges_the_owner_queue_and_reports_the_owner_depth_pg() {
        use crate::services::turn_orchestrator::{PendingQueueItem, v2_queue};
        let temp = tempfile::tempdir().expect("runtime root");
        let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        let channel = ChannelId::new(6_813_760);
        sqlx::query("INSERT INTO agents (id, name, discord_channel_cc) VALUES ($1, $1, $2)")
            .bind("agent-sessionless")
            .bind(channel.get().to_string())
            .execute(&pool)
            .await
            .unwrap();
        let shared = crate::services::discord::host_teardown_fixture_test_host::shared_on(&pool);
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
        let row = rows.iter().find(|row| row["channel_id"] == channel.get());
        let depth = row.map(|row| &row["queue_depth"]);
        assert_eq!(depth, Some(&body["queued_remaining"]), "{detail}");
        pool.close().await;
        pg_db.drop().await;
    }
}

#[cfg(test)]
#[path = "queue_api_forwarding_tests.rs"]
pub(crate) mod forwarding_tests;
