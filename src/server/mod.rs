mod bind_security_diagnostics;
mod campaign_deploy_checks;
mod dashboard_auth;
mod dashboard_events;
mod dashboard_provision;
mod dashboard_reads;
#[cfg(test)]
mod database_fixture_invariant_tests;
mod github_sync;
pub(crate) mod maintenance;
mod maintenance_tick;
mod outbox_actionable_delivery;
mod outbox_delivery_alert;
pub(crate) mod outbox_worker;
use outbox_worker::message_outbox_loop;
use outbox_worker::settle::{
    self, MessageOutboxFailureAction, PendingMessageOutboxRow, message_outbox_failure_action,
};
mod rate_limit_profiles;
mod rate_limit_sync;
use rate_limit_profiles::{sync_named_profile_rate_limits, upsert_rate_limit_cache_entry};
pub mod routes;
mod routine_runtime;
mod single_flight;
mod web_surface;
mod worker_recovery;
mod worker_registry;
pub mod ws;

use std::sync::{Arc, OnceLock};

use anyhow::Result;
use serde::Serialize;
use sqlx::{PgPool, Row};

use crate::db::postgres::AdvisoryLockLease;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::config::Config;
use crate::services::chat::status::HealthRegistry;
use crate::services::cluster::node_registry;

const MEMORY_HEALTH_STARTUP_REASON: &str = "startup";
const MESSAGE_OUTBOX_CLAIM_STALE_SECS: i64 = 300;
const CLAUDE_RATE_LIMIT_FORCED_REFRESH_TIMEOUT: Duration = Duration::from_secs(8);

fn claude_rate_limit_refresh_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

async fn try_acquire_pg_singleton_lock(
    pool: &PgPool,
    lock_id: i64,
    job_name: &str,
) -> std::result::Result<Option<AdvisoryLockLease>, String> {
    AdvisoryLockLease::try_acquire(pool, lock_id, job_name).await
}

async fn release_pg_singleton_lock(lease: AdvisoryLockLease, lock_id: i64, job_name: &str) {
    if let Err(error) = lease.unlock().await {
        tracing::warn!("[{job_name}] failed to release advisory lock {lock_id}: {error}");
    }
}

async fn refresh_memory_health_for_startup() {
    crate::services::memory::refresh_backend_health(MEMORY_HEALTH_STARTUP_REASON).await;
}

pub(crate) async fn run(
    mut config: Config,
    health_registry: Option<Arc<HealthRegistry>>,
    pg_pool: Option<PgPool>,
    on_listening: impl FnOnce(std::net::SocketAddr),
) -> Result<()> {
    crate::config::validate_config(&config)?;
    crate::services::running_binary::initialize();
    let modules = config.cluster.runtime_profile.modules();
    let pg_pool = match pg_pool {
        Some(pool) => Some(pool),
        None => {
            let pool = crate::services::settings::startup::connect(&config)
                .await
                .map_err(anyhow::Error::msg)?;
            if let Some(pool_ref) = pool.as_ref() {
                crate::db::postgres::with_startup_advisory_lock(pool_ref, || async {
                    crate::db::postgres::migrate(pool_ref).await?;
                    crate::services::settings::join::prepare_server(pool_ref, &mut config).await
                })
                .await
                .map_err(anyhow::Error::msg)?;
            }
            pool
        }
    };
    let Some(runtime_pool) = pg_pool.as_ref() else {
        anyhow::bail!("PostgreSQL is required for AgentDesk server runtime");
    };
    crate::logging::pg_census::register_runtime_pool(runtime_pool);
    crate::services::observability::init_observability(pg_pool.clone());
    let _claude_tui_hook_endpoint =
        if crate::services::provider_hosting::any_requested_tui_hosting_driver_available(&config) {
            let endpoint = config.server.local_base_url();
            tracing::info!(
                endpoint,
                "claude_tui hook receiver published on dcserver HTTP port"
            );
            Some(crate::services::claude_tui::hook_server::publish_hook_endpoint(endpoint))
        } else {
            None
        };

    let mut updates = crate::config_live_reload::subscribe();
    if let Err(error) = crate::services::settings::join::publish(runtime_pool, &config).await {
        tracing::warn!(%error, "could not publish runner settings");
    }
    let cluster_runtime = node_registry::bootstrap(&config, pg_pool.clone()).await;
    if let Some(registry) = &health_registry {
        drop(adk_discord::connect::start_command_bot(
            registry,
            &cluster_runtime,
            pg_pool.clone(),
            &config,
        ));
    }
    let cluster_instance_id = cluster_runtime.instance_id().to_string();

    let mut worker_registry = worker_registry::SupervisedWorkerRegistry::new(
        config.clone(),
        health_registry.clone(),
        pg_pool.clone().map(Arc::new),
        cluster_runtime,
    );
    {
        worker_registry.transcript_context = || {
            if crate::config::test_instance::requested() {
                return None;
            }
            Some((
                dirs::home_dir()?,
                crate::config::runtime_root()?,
                crate::config::session_hosts::local_node(),
            ))
        };
    }
    refresh_memory_health_for_startup().await;
    worker_registry.start_after_boot_reconcile()?;
    if modules.dashboard {
        routes::receipt::spawn_token_analytics_cache_prewarm();
    }

    let dashboard_dir = dashboard_provision::prepare_dashboard(modules.dashboard).await;

    let broadcast_tx = crate::eventbus::new_broadcast();
    let dashboard_reads = modules
        .dashboard
        .then(|| dashboard_events::spawn(runtime_pool, broadcast_tx.clone()));
    let batch_buffer = worker_registry.start_after_websocket_broadcast(broadcast_tx.clone())?;
    let (bind_host, bind_decision) = routes::resolve_secure_bind_host(&config);
    bind_security_diagnostics::log_decision(&config, &bind_host, &bind_decision);
    let addr = format!("{}:{}", bind_host, config.server.port);
    let listener = crate::services::platform::network::bind_tcp_listener(&addr)
        .await
        .map_err(|error| {
            let reason = match error.kind() {
                std::io::ErrorKind::AddrInUse => "이미 사용 중인 포트입니다",
                std::io::ErrorKind::PermissionDenied => "포트를 열 권한이 없습니다",
                _ => "주소를 사용할 수 없습니다",
            };
            anyhow::anyhow!(
                "{addr}에서 HTTP 서버를 시작하지 못했습니다. {reason} ({error}). \
                 server.host를 확인하고 server.port를 빈 포트로 바꾼 뒤 다시 실행하세요."
            )
        })?;
    let addr = listener.local_addr()?;
    crate::config::test_instance::lifecycle::bound_listener(addr).map_err(anyhow::Error::msg)?;
    let device_listener = match config.mobile.listen_port {
        Some(port) if modules.dashboard => open_device_port(port).await,
        Some(port) => {
            tracing::warn!(
                port,
                "mobile.listen_port stays closed: it needs runtime_profile full"
            );
            None
        }
        None => None,
    };
    let mut served_config = config.clone();
    if device_listener.is_none() {
        served_config.mobile.access = crate::config::MobileAccess::None;
    }

    let control_plane_auth_state = routes::AppState {
        pg_pool: pg_pool.clone(),
        config: Arc::new(served_config),
        broadcast_tx: broadcast_tx.clone(),
        batch_buffer: batch_buffer.clone(),
        health_registry: health_registry.clone(),
        cluster_instance_id: Some(cluster_instance_id.clone()),
    };

    routes::start_imessage(crate::services::imsg_reply::channel_role(), || {
        control_plane_auth_state.clone()
    });
    let (app, devices) = web_surface::router(
        control_plane_auth_state,
        &dashboard_dir,
        _claude_tui_hook_endpoint.is_some(),
    );
    let app = match dashboard_reads {
        Some(reads) => app.layer(axum::Extension(reads)),
        None => app,
    };

    let app = crate::config::test_instance::lifecycle::with_control_routes(app)
        .map_err(anyhow::Error::msg)?;
    let devices = device_listener
        .zip(devices)
        .map(|(listener, router)| axum::serve(listener, router).into_future());
    tracing::info!("HTTP server listening on {addr}");
    on_listening(addr);
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .into_future();
    let serve = crate::logging::pg_census::sampling_pool_while(
        runtime_pool,
        crate::db::postgres::pressure_snapshot,
        server,
    );
    let refresh = async {
        while updates.changed().await.is_ok() {
            let next = updates.borrow_and_update().clone();
            if let Some(next) = next
                && let Err(error) =
                    crate::services::settings::join::publish(runtime_pool, &next).await
            {
                tracing::warn!(%error, "could not refresh runner settings");
            }
        }
    };
    tokio::select! {
        result = serve => result?,
        () = refresh => {}
        result = async {
            match devices {
                Some(devices) => devices.await,
                None => std::future::pending().await,
            }
        } => result?,
    }
    Ok(())
}

async fn open_device_port(port: u16) -> Option<tokio::net::TcpListener> {
    let addr = format!("127.0.0.1:{port}");
    match crate::services::platform::network::bind_tcp_listener(&addr).await {
        Ok(listener) => {
            tracing::info!("device port listening on {addr}");
            Some(listener)
        }
        Err(error) => {
            tracing::error!(%addr, %error, "device port could not open; connected phones cannot read");
            None
        }
    }
}

async fn record_github_sync_execution_pg(
    pg_pool: &PgPool,
    status: &str,
    elapsed: std::time::Duration,
) {
    let now_ms = chrono::Utc::now().timestamp_millis().to_string();
    let elapsed_ms = elapsed.as_millis().to_string();
    for (key, value) in [
        ("last_tick_github_sync_ms", now_ms.as_str()),
        ("last_tick_github_sync_status", status),
        ("last_tick_github_sync_duration_ms", elapsed_ms.as_str()),
    ] {
        let _ = crate::db::postgres::shared_config::put_kv_meta(pg_pool, key, value).await;
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ClaudeRateLimitRefreshOutcome {
    pub triggered: bool,
    pub dispatch_gate_refreshed: bool,
    pub refreshed_at: Option<i64>,
    pub reason: Option<&'static str>,
    pub error: Option<String>,
}

impl ClaudeRateLimitRefreshOutcome {
    fn scheduled() -> Self {
        Self {
            triggered: true,
            dispatch_gate_refreshed: false,
            refreshed_at: None,
            reason: Some("refresh_scheduled"),
            error: None,
        }
    }

    fn skipped(reason: &'static str) -> Self {
        Self {
            triggered: false,
            dispatch_gate_refreshed: false,
            refreshed_at: None,
            reason: Some(reason),
            error: None,
        }
    }

    fn failed(error: anyhow::Error) -> Self {
        Self {
            triggered: false,
            dispatch_gate_refreshed: false,
            refreshed_at: None,
            reason: Some("sync_failed"),
            error: Some(error.to_string()),
        }
    }
}

pub(crate) fn spawn_claude_rate_limit_refresh_if_leader(
    pg_pool: PgPool,
) -> ClaudeRateLimitRefreshOutcome {
    if !worker_registry::rate_limit_sync_active() {
        return ClaudeRateLimitRefreshOutcome::skipped("rate_limit_sync_not_active_on_this_node");
    }

    tokio::spawn(async move {
        match tokio::time::timeout(
            CLAUDE_RATE_LIMIT_FORCED_REFRESH_TIMEOUT,
            trigger_claude_rate_limit_refresh_if_leader(&pg_pool),
        )
        .await
        {
            Ok(outcome) if outcome.error.is_none() => {
                tracing::info!(
                    triggered = outcome.triggered,
                    dispatch_gate_refreshed = outcome.dispatch_gate_refreshed,
                    refreshed_at = ?outcome.refreshed_at,
                    reason = ?outcome.reason,
                    "[rate-limit-sync] dashboard-triggered Claude refresh completed"
                );
            }
            Ok(outcome) => {
                tracing::warn!(
                    reason = ?outcome.reason,
                    error = ?outcome.error,
                    "[rate-limit-sync] dashboard-triggered Claude refresh failed"
                );
            }
            Err(_) => {
                tracing::warn!(
                    timeout_secs = CLAUDE_RATE_LIMIT_FORCED_REFRESH_TIMEOUT.as_secs(),
                    "[rate-limit-sync] dashboard-triggered Claude refresh timed out"
                );
            }
        }
    });

    ClaudeRateLimitRefreshOutcome::scheduled()
}

pub(crate) async fn trigger_claude_rate_limit_refresh_if_leader(
    pg_pool: &PgPool,
) -> ClaudeRateLimitRefreshOutcome {
    if !worker_registry::rate_limit_sync_active() {
        return ClaudeRateLimitRefreshOutcome::skipped("rate_limit_sync_not_active_on_this_node");
    }

    match rate_limit_sync::sync_claude_rate_limit_cache_once_and_refresh_dispatch_gate_serialized(
        pg_pool,
    )
    .await
    {
        Ok(_) => ClaudeRateLimitRefreshOutcome {
            triggered: true,
            dispatch_gate_refreshed: true,
            refreshed_at: Some(chrono::Utc::now().timestamp()),
            reason: None,
            error: None,
        },
        Err(error) => ClaudeRateLimitRefreshOutcome::failed(error),
    }
}

async fn refresh_dispatch_gate_snapshots(pg_pool: &PgPool) {
    crate::services::provider_usage::snapshots::refresh_provider_pressure_from_db(pg_pool).await;
}

fn measured_quota_percent(value: Option<f64>) -> Option<f64> {
    value.filter(|value| value.is_finite() && *value >= 0.0)
}

#[cfg(test)]
mod message_outbox_retry_tests {
    use super::drain_message_outbox_batch_once;
    use sqlx::Row as _;

    #[tokio::test]
    async fn drain_skips_a_row_reclaimed_before_delivery_pg() {
        let Some(pg_db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
            "agentdesk_drain_delivery_fence",
            "worker delivery fence drain integration",
        )
        .await
        else {
            return;
        };
        let pool = pg_db.connect_and_migrate().await;
        for target in ["channel:777", "channel:778"] {
            let inserted = crate::services::message_outbox::enqueue_outbox_pg_with_ttl(
                &pool,
                crate::services::message_outbox::OutboxMessage {
                    target,
                    content: "fenced body",
                    bot: "notify",
                    source: "system",
                    reason_code: Some("fence"),
                    session_key: Some(target),
                },
                300,
            )
            .await
            .expect("enqueue outbox row");
            assert!(inserted);
        }

        let observed = std::sync::Arc::new(std::sync::Mutex::new(Vec::<i64>::new()));
        let drained = drain_message_outbox_batch_once(&pool, Some("fence-drain-test"), |row| {
            let (observed, pool) = (observed.clone(), pool.clone());
            async move {
                observed
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .push(row.id);
                sqlx::query("UPDATE message_outbox SET claim_owner = 'new-owner' WHERE id <> $1")
                    .bind(row.id)
                    .execute(&pool)
                    .await
                    .expect("reclaim the other row");
                ("200 OK".to_string(), String::new())
            }
        })
        .await;

        assert_eq!(drained, 2, "both rows are claimed and accounted for");
        let delivered = observed
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        assert_eq!(
            delivered.len(),
            1,
            "a reclaimed row must never reach deliver()"
        );
        let row = sqlx::query(
            "SELECT status, claim_owner, delivery_fence_checked_at
               FROM message_outbox WHERE id <> $1",
        )
        .bind(delivered[0])
        .fetch_one(&pool)
        .await
        .expect("load reclaimed row");
        assert_eq!(row.get::<String, _>("status"), "processing");
        assert_eq!(row.get::<String, _>("claim_owner"), "new-owner");
        assert!(
            row.get::<Option<chrono::DateTime<chrono::Utc>>, _>("delivery_fence_checked_at")
                .is_none()
        );

        pool.close().await;
        pg_db.drop().await;
    }
}

use outbox_worker::claim::{claim_pending_message_outbox_batch_pg, holds_claim_lease_pg};

#[cfg(test)]
pub(crate) mod mailbox_fixture {
    use super::*;
    pub(crate) async fn stop_before_post(pool: &PgPool) {
        let rows = claim_pending_message_outbox_batch_pg(pool, "stopped").await;
        let [row] = rows.as_slice() else {
            panic!("expected one publication")
        };
        outbox_actionable_delivery::routing_notice::checkpoint(pool, row, 0, None)
            .await
            .unwrap();
        sqlx::query("UPDATE message_outbox SET claimed_at=now()-interval '46 seconds' WHERE id=$1")
            .bind(row.id)
            .execute(pool)
            .await
            .unwrap();
    }
    pub(crate) async fn interrupted(pool: &PgPool, registry: &HealthRegistry, worker: &str) {
        let batch = claim_pending_message_outbox_batch_pg(pool, worker).await;
        assert_eq!(batch.len(), 1);
        let row = &batch[0];
        assert!(holds_claim_lease_pg(pool, row).await.unwrap());
        let result = outbox_actionable_delivery::deliver(registry, pool, row).await;
        let (status, error) = result.response();
        assert_eq!(status, "503 Service Unavailable");
        let retry = MessageOutboxFailureAction::Retry {
            retry_count: row.retry_count + 1,
            backoff_secs: 0,
        };
        assert!(settle::settle_outbox_lease_pg(pool, row, Some((error, retry))).await);
    }
}

async fn drain_message_outbox_batch_once<F, Fut, Attempt>(
    pg_pool: &PgPool,
    claim_owner: Option<&str>,
    mut deliver: F,
) -> usize
where
    F: FnMut(PendingMessageOutboxRow) -> Fut,
    Fut: std::future::Future<Output = Attempt>,
    Attempt: Into<outbox_actionable_delivery::DeliveryAttempt>,
{
    let pending =
        claim_pending_message_outbox_batch_pg(pg_pool, claim_owner.unwrap_or("message-outbox"))
            .await;
    if pending.is_empty() {
        return 0;
    }

    for row in &pending {
        if crate::db::message_outbox::setup_notice::handles(&row.source, row.reason_code.as_deref())
        {
            outbox_actionable_delivery::run_setup(
                pg_pool,
                row.clone(),
                MESSAGE_OUTBOX_CLAIM_STALE_SECS,
                &mut deliver,
            )
            .await;
            continue;
        }
        if crate::services::message_outbox::routine_incident::is_fenced(
            &row.source,
            row.reason_code.as_deref(),
        ) {
            outbox_actionable_delivery::routine_incident::deliver(pg_pool, row, || {
                let pending = deliver(row.clone());
                async move { pending.await.into() }
            })
            .await;
            continue;
        }
        let lease = holds_claim_lease_pg(pg_pool, row).await;
        if !matches!(lease, Ok(true)) {
            tracing::warn!(
                outbox_id = row.id,
                claim_owner = %row.claim_owner,
                error = ?lease.err(),
                "[outbox] claim lease not confirmed, skipping send"
            );
            continue;
        }
        let attempt: outbox_actionable_delivery::DeliveryAttempt =
            deliver(row.clone()).await.into();
        let (status, err_text) = attempt.into_response();
        if status == "200 OK" {
            if settle::settle_outbox_lease_pg(pg_pool, row, None).await {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::debug!(
                    "[{ts}] [outbox] ✅ delivered msg {} → {}",
                    row.id,
                    row.target
                );
            }
        } else {
            let error_text = format!("{status}: {err_text}");
            let action = outbox_actionable_delivery::failure_action(row, &status);
            let settled =
                settle::settle_outbox_lease_pg(pg_pool, row, Some((&error_text, action))).await;
            if settled && matches!(action, MessageOutboxFailureAction::Fail { .. }) {
                outbox_delivery_alert::note_terminal_outbox_delivery_failure(row, &error_text);
                if row.reason_code.as_deref() == Some("remote_agent.publish") {
                    continue;
                }
            }
            tracing::warn!(
                "[outbox] ❌ msg {} → {} failed: {status} ({action:?})",
                row.id,
                row.target
            );
        }
    }

    pending.len()
}

#[cfg(test)]
mod control_plane_auth_tests {
    use std::net::SocketAddr;
    use std::sync::Arc;

    use axum::Router;
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use axum::http::{Method, Request, StatusCode, header::AUTHORIZATION};
    use tower::ServiceExt;

    use crate::server::routes::AppState;
    use crate::server::routes::auth::auth_middleware;
    use crate::services::claude_tui::hook_server::{
        HookServerState, hook_receiver_router_with_state,
    };

    fn test_app_state(auth_token: Option<&str>) -> AppState {
        let mut config = crate::config::Config::default();
        config.server.host = "0.0.0.0".to_string();
        config.server.auth_token = auth_token.map(str::to_string);
        let tx = crate::eventbus::new_broadcast();
        let buf = crate::eventbus::spawn_batch_flusher(tx.clone());
        AppState {
            pg_pool: None,
            config: Arc::new(config),
            broadcast_tx: tx,
            batch_buffer: buf,
            health_registry: None,
            cluster_instance_id: None,
        }
    }

    fn protected_hook_router(auth_token: Option<&str>) -> Router {
        hook_receiver_router_with_state(HookServerState::new()).layer(
            axum::middleware::from_fn_with_state(test_app_state(auth_token), auth_middleware),
        )
    }

    fn hook_request(peer: &str, token: Option<&str>) -> Request<Body> {
        let mut request = Request::builder()
            .method(Method::POST)
            .uri("/hooks/claude/Stop?session_id=sess-auth")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"hook_event_name":"Stop"}"#))
            .expect("build request");
        request.extensions_mut().insert(ConnectInfo(
            peer.parse::<SocketAddr>().expect("valid socket addr"),
        ));
        if let Some(token) = token {
            request.headers_mut().insert(
                AUTHORIZATION,
                format!("Bearer {token}").parse().expect("valid bearer"),
            );
        }
        request
    }

    #[tokio::test]
    async fn hook_receiver_rejects_unauthenticated_non_loopback_when_unconfigured() {
        let app = protected_hook_router(None);

        let response = app
            .oneshot(hook_request("10.0.0.5:8791", None))
            .await
            .expect("response");

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
}
