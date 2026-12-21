//! `POST /api/agents/{id}/turn/deliver`: human input that starts or queues a turn.

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::AppState;
use super::agents_turn_target::target_error as failure;
use super::agents_turn_target::{AgentTurnTarget, resolve_agent_turn_target};
use super::auth::HumanInputCaller;
use crate::domain::human_input::{HumanInputDelivery, HumanInputError};
use crate::services::agents::input_result::{MAX_ORIGIN_ID_LEN, validate_public_origin};
use crate::services::discord::health::{
    HealthRegistry, HumanInputRequest, ThreadTurnRuntime, deliver_human_input, deliver_with_reply,
    preflight_human_input,
};
use crate::services::imsg_reply;

pub(super) mod agy_input;
mod audit;
mod legacy_origin;
mod origin_admission;

const MAX_SOURCE_LEN: usize = 64;

#[derive(Debug, Deserialize)]
struct DeliverTurnInputBody {
    text: String,
    author_discord_user_id: String,
    #[serde(default)]
    channel_id: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    origin_id: Option<String>,
}

type RouteResponse = (StatusCode, Json<Value>);

#[cfg(test)]
#[derive(Clone, Default)]
pub(crate) struct DeliveryProbe {
    pub calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub entered: Option<std::sync::Arc<tokio::sync::Notify>>,
    pub release: Option<std::sync::Arc<tokio::sync::Notify>>,
}

#[cfg(test)]
tokio::task_local! {
    pub(super) static ADMISSION_ENABLED_FOR_TEST: bool;
    pub(crate) static DELIVERY_PROBE_FOR_TEST: DeliveryProbe;
}

fn admission_enabled() -> bool {
    #[cfg(test)]
    if let Ok(enabled) = ADMISSION_ENABLED_FOR_TEST.try_with(|enabled| *enabled) {
        return enabled;
    }
    imsg_reply::is_enabled()
}

async fn observed_delivery(
    registry: &HealthRegistry,
    request: HumanInputRequest,
    reply: Option<imsg_reply::ReplyObligation>,
) -> Result<HumanInputDelivery, HumanInputError> {
    observed_execution(async {
        match reply {
            Some(reply) => deliver_with_reply(registry, request, reply).await,
            None => deliver_human_input(registry, request).await,
        }
    })
    .await
}

async fn observed_execution(
    delivery: impl std::future::Future<Output = Result<HumanInputDelivery, HumanInputError>>,
) -> Result<HumanInputDelivery, HumanInputError> {
    #[cfg(test)]
    if let Ok(probe) = DELIVERY_PROBE_FOR_TEST.try_with(Clone::clone) {
        probe
            .calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(entered) = probe.entered {
            entered.notify_one();
        }
        if let Some(release) = probe.release {
            release.notified().await;
        }
    }
    let result = delivery.await;
    #[cfg(all(test, unix))]
    super::imessage_input_notice_tests::record_delivery_for_test(&result);
    result
}

pub(super) fn verified_worker_parent(
    state: &AppState,
    parent: &str,
    headers: &axum::http::HeaderMap,
    peer: Option<std::net::SocketAddr>,
) -> Result<u64, RouteResponse> {
    if super::auth::human_input_caller(&state.config, headers, peer).is_none() {
        return Err(failure(StatusCode::FORBIDDEN, "caller_not_allowed"));
    }
    let numeric = |value: &str| value.trim().parse::<u64>().ok().filter(|id| *id > 0);
    let Some(parent) = numeric(parent) else {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "thread_worker_parent_invalid",
        ));
    };
    let context = headers
        .get("x-channel-id")
        .and_then(|value| value.to_str().ok());
    if context.and_then(numeric) != Some(parent) {
        return Err(failure(
            StatusCode::FORBIDDEN,
            "thread_worker_context_mismatch",
        ));
    }
    Ok(parent)
}

fn bad_request(error: &str) -> RouteResponse {
    failure(StatusCode::BAD_REQUEST, error)
}

/// A request cannot name the Decision source itself: only an approved PG event delivers under it.
pub(super) fn refuse_decision_source(
    source: Option<&str>,
    metadata: Option<&Value>,
) -> Option<RouteResponse> {
    use crate::services::discord::decision_drain::{SOURCE_REFUSED, self_declared};
    self_declared(source, metadata).then(|| bad_request(SOURCE_REFUSED))
}

/// Only a canonical positive decimal snowflake is accepted, so no alternate
/// spelling can alias an allowed id.
fn parse_author_id(raw: &str) -> Option<u64> {
    let canonical = !raw.starts_with('0') && raw.len() <= 20;
    let digits = !raw.is_empty() && raw.bytes().all(|byte| byte.is_ascii_digit());
    (canonical && digits)
        .then(|| raw.parse::<u64>().ok())
        .flatten()
}

fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// The caller extractor comes first: a caller the server did not authenticate is refused
/// before the path or the body is read, so a body author alone never admits input.
pub async fn deliver_turn_input(
    caller: HumanInputCaller,
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> RouteResponse {
    let Ok(body) = serde_json::from_slice::<DeliverTurnInputBody>(&body) else {
        return bad_request("invalid_body");
    };
    let notice = super::imessage_input_notice::notice_line(body.source.as_deref(), &body.text);
    let text = body.text.trim();
    if text.is_empty() {
        super::imessage_input_notice::not_echoed(notice.as_deref(), 0, "deliver", "text_required");
        return bad_request("text_required");
    }
    let Some(author_id) = parse_author_id(&body.author_discord_user_id) else {
        super::imessage_input_notice::not_echoed(
            notice.as_deref(),
            0,
            "deliver",
            "invalid_author_id",
        );
        return bad_request("invalid_author_id");
    };
    let source = non_empty(body.source).unwrap_or_else(|| "external".to_string());
    if source.len() > MAX_SOURCE_LEN {
        return bad_request("source_too_long");
    }
    let obligations_enabled = imsg_reply::enabled_for_source(admission_enabled(), &source);
    let raw_origin = body.origin_id;
    if let Err(error) = validate_public_origin(raw_origin.as_deref()) {
        super::imessage_input_notice::not_echoed(notice.as_deref(), 0, "deliver", error);
        return bad_request(error);
    }
    let origin_id = if obligations_enabled {
        raw_origin
            .clone()
            .filter(|origin| !origin.trim().is_empty())
    } else {
        non_empty(raw_origin.clone())
    };
    if obligations_enabled && origin_id.is_none() {
        super::imessage_input_notice::not_echoed(
            notice.as_deref(),
            0,
            "deliver",
            "origin_id_required",
        );
        return bad_request("origin_id_required");
    }
    if origin_id
        .as_ref()
        .is_some_and(|origin| origin.len() > MAX_ORIGIN_ID_LEN)
    {
        super::imessage_input_notice::not_echoed(notice.as_deref(), 0, "deliver", "invalid_origin");
        return bad_request("origin_id_too_long");
    }
    // The input as the delivery stores it; the Decision source is refused on exactly these fields.
    let human_input = json!({"human_input": {
        "source": source,
        "origin_id": origin_id,
        "author_discord_user_id": author_id.to_string(),
    }});
    if let Some(refused) = refuse_decision_source(Some(&source), Some(&human_input)) {
        return refused;
    }

    let Some(pool) = state.pg_pool_ref() else {
        super::imessage_input_notice::not_echoed(
            notice.as_deref(),
            0,
            "deliver",
            "pool_unavailable",
        );
        return failure(StatusCode::SERVICE_UNAVAILABLE, "postgres pool unavailable");
    };
    let provider_override = non_empty(body.provider);
    let channel_override = non_empty(body.channel_id);
    let target = match resolve_agent_turn_target(
        pool,
        state.health_registry.as_deref(),
        &id,
        provider_override.as_deref(),
        channel_override.as_deref(),
    )
    .await
    {
        Ok(target) => target,
        Err(response) => {
            super::imessage_input_notice::not_echoed(
                notice.as_deref(),
                0,
                "deliver",
                "invalid_target",
            );
            return response;
        }
    };
    let channel_id = target.channel_id;
    let agy = if let Some(gate) =
        imsg_reply::agy_input::selected(&target.provider, channel_id, target.logical_channel())
    {
        match agy_input::validate_origin(&source, raw_origin.as_deref()) {
            Ok(origin) => Some((gate, origin)),
            Err(response) => return response,
        }
    } else {
        None
    };
    let thread = &target.thread;
    let Some(registry) = state.health_registry.as_deref() else {
        super::imessage_input_notice::not_echoed(
            notice.as_deref(),
            channel_id,
            "deliver",
            "runtime_unavailable",
        );
        return failure(StatusCode::SERVICE_UNAVAILABLE, "runtime_unavailable");
    };

    let channel_name_hint = (thread.is_none()
        && !target.primary_channel.chars().all(|ch| ch.is_ascii_digit()))
    .then(|| target.primary_channel.clone());
    let request = HumanInputRequest {
        channel_id: poise::serenity_prelude::ChannelId::new(channel_id),
        provider: target.provider.clone(),
        text: text.to_string(),
        author_id,
        source: source.clone(),
        metadata: Some(human_input),
        channel_name_hint,
    };
    imsg_reply::audit_receipts::flush_originless(pool).await;
    let audit = audit::DeliveryAudit::new(pool, registry, &target, caller.auth_strength());
    if let Some((gate, origin)) = agy {
        return agy_input::deliver(
            &audit,
            gate,
            request,
            (&id, origin, notice.as_deref()),
            obligations_enabled,
        )
        .await;
    }
    if let Some(origin_id) = origin_id.as_deref() {
        let provider = request.provider.clone();
        let input = imsg_reply::AdmissionInput {
            origin_id,
            agent_id: &id,
            provider: provider.as_str(),
            channel_id,
            author_id,
            source: &source,
            text,
        };
        if !obligations_enabled {
            return legacy_origin::deliver(&audit, &input, request, notice.as_deref()).await;
        }
        let reply = imsg_reply::ReplyObligation::new(pool.clone(), origin_id);
        origin_admission::deliver(&audit, &input, request, notice.as_deref(), reply).await
    } else {
        let identity = format!("request:{}", uuid::Uuid::new_v4());
        let (result, entry) = audit
            .delivered(
                &identity,
                notice.as_deref(),
                deliver_without_origin(registry, thread.as_ref(), request).await,
            )
            .await;
        if let Some(entry) = entry {
            imsg_reply::audit_receipts::record_originless(pool, entry).await;
        }
        delivery_response(channel_id, result)
    }
}

async fn preflight_delivery(
    registry: &HealthRegistry,
    thread: Option<&ThreadTurnRuntime>,
    request: &HumanInputRequest,
) -> Result<(), HumanInputError> {
    if let Some(thread) = thread {
        thread.author_allowed(request.author_id).await
    } else {
        preflight_human_input(
            registry,
            request.channel_id,
            &request.provider,
            request.author_id,
        )
        .await
    }
}

pub(super) async fn deliver_without_origin(
    registry: &HealthRegistry,
    thread: Option<&ThreadTurnRuntime>,
    request: HumanInputRequest,
) -> Result<HumanInputDelivery, HumanInputError> {
    if let Some(thread) = thread {
        let prepared = registry
            .prepare_external_human_input_on(request, None, Some(thread))
            .await?;
        observed_execution(prepared).await
    } else {
        observed_delivery(registry, request, None).await
    }
}

fn delivery_response(
    channel_id: u64,
    result: Result<HumanInputDelivery, HumanInputError>,
) -> RouteResponse {
    let channel = channel_id.to_string();
    // `inject_veto` and `detail` are omitted when unset; with injection off only the base fields remain.
    let ok = |delivery: &str, turn_id: Option<String>, reason: Option<&str>, extra: Value| {
        let mut body = json!({
            "ok": true,
            "delivery": delivery,
            "turn_id": turn_id,
            "channel_id": channel,
            "reason": reason,
        });
        if let (Some(body), Value::Object(extra)) = (body.as_object_mut(), extra) {
            body.extend(extra);
        }
        (StatusCode::OK, Json(body))
    };
    match result {
        Ok(HumanInputDelivery::Started { turn_id }) => {
            ok("started", Some(turn_id), None, json!({}))
        }
        Ok(HumanInputDelivery::Queued {
            turn_id,
            reason,
            inject_veto,
        }) => {
            let extra = inject_veto.map_or_else(|| json!({}), |veto| json!({"inject_veto": veto}));
            ok("queued", Some(turn_id), Some(&reason), extra)
        }
        Ok(HumanInputDelivery::Injected { turn_id }) => ok("injected", turn_id, None, json!({})),
        Ok(HumanInputDelivery::Unconfirmed { turn_id, detail }) => ok(
            "unconfirmed",
            turn_id,
            Some("inject_unconfirmed"),
            json!({"detail": detail}),
        ),
        Err(HumanInputError::AuthorNotAllowed) => {
            failure(StatusCode::FORBIDDEN, "author_not_allowed")
        }
        Err(HumanInputError::InvalidTarget(detail)) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"ok": false, "error": "invalid_target", "detail": detail})),
        ),
        Err(HumanInputError::RuntimeUnavailable(detail)) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"ok": false, "error": "runtime_unavailable", "detail": detail})),
        ),
        Err(HumanInputError::QueueRefused(detail)) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"ok": false, "error": "queue_refused", "detail": detail})),
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Method, Request, StatusCode},
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::super::{AppState, domains};
    use crate::services::discord::health::HealthRegistry;

    #[test]
    fn invalid_turn_target_is_422() {
        let (status, body) = super::delivery_response(
            101,
            Err(super::HumanInputError::InvalidTarget(
                "provider mismatch".into(),
            )),
        );
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body.0["error"], "invalid_target");
    }

    #[test]
    fn each_delivery_carries_only_its_documented_fields() {
        use super::HumanInputDelivery::{Injected, Queued, Started, Unconfirmed};
        let queued = |veto: Option<&str>| Queued {
            turn_id: "discord:7:9".into(),
            reason: "external_turn_active".into(),
            inject_veto: veto.map(str::to_string),
        };
        #[rustfmt::skip]
        let cases = [
            (Started { turn_id: "discord:7:9".into() }, json!({"delivery": "started", "turn_id": "discord:7:9", "reason": null})),
            (queued(None), json!({"delivery": "queued", "turn_id": "discord:7:9", "reason": "external_turn_active"})),
            (queued(Some("not_busy")), json!({"delivery": "queued", "turn_id": "discord:7:9", "reason": "external_turn_active", "inject_veto": "not_busy"})),
            (Injected { turn_id: None }, json!({"delivery": "injected", "turn_id": null, "reason": null})),
            (Unconfirmed { turn_id: Some("discord:7:5".into()), detail: "not_observed".into() },
                json!({"delivery": "unconfirmed", "turn_id": "discord:7:5", "reason": "inject_unconfirmed", "detail": "not_observed"})),
        ];
        for (delivery, fields) in cases {
            let (status, body) = super::delivery_response(7, Ok(delivery));
            let mut expected = json!({"ok": true, "channel_id": "7"});
            expected
                .as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            assert_eq!((status, body.0), (StatusCode::OK, expected));
        }
    }

    pub(super) fn router(
        pg_pool: Option<sqlx::PgPool>,
        health_registry: Option<Arc<HealthRegistry>>,
    ) -> Router {
        router_with(crate::config::Config::default(), pg_pool, health_registry)
    }

    fn router_with(
        config: crate::config::Config,
        pg_pool: Option<sqlx::PgPool>,
        health_registry: Option<Arc<HealthRegistry>>,
    ) -> Router {
        let broadcast_tx = crate::eventbus::new_broadcast();
        let batch_buffer = crate::eventbus::spawn_batch_flusher(broadcast_tx.clone());
        let state = AppState {
            pg_pool,
            config: Arc::new(config),
            broadcast_tx,
            batch_buffer,
            health_registry,
            cluster_instance_id: None,
        };
        domains::runtime::router(state.clone()).with_state(state)
    }

    pub(super) async fn deliver(app: &Router, agent: &str, body: &str) -> (StatusCode, Value) {
        post(app, &format!("/agents/{agent}/turn/deliver"), body).await
    }

    pub(super) async fn retry_across_nodes<S, C>(
        root: &crate::config::TestRuntimeRootGuard,
        pool: &sqlx::PgPool,
        pending: &crate::db::imsg_reply::Obligation,
        probe: &super::DeliveryProbe,
        send: impl Fn() -> S,
        count_audits: impl Fn() -> C,
    ) -> (StatusCode, Value)
    where
        S: Future<Output = (StatusCode, Value)>,
        C: Future<Output = sqlx::Result<i64>>,
    {
        use std::fs;
        use std::path::{Path, PathBuf};
        use std::sync::atomic::Ordering;

        fn only_entry(dir: &Path) -> PathBuf {
            let mut entries = fs::read_dir(dir).unwrap();
            let entry = entries.next().unwrap().unwrap();
            assert!(entries.next().is_none(), "unexpected entries in {dir:?}");
            entry.path()
        }

        let obligation = || crate::db::imsg_reply::read_obligation(pool, &pending.origin_id);
        let store = root.path().join("runtime/turn_delivery_origin_audit");
        let node_a = root.path().join("node-a");
        let receipt = only_entry(&only_entry(&store));
        let original = fs::read(&receipt).unwrap();
        let switch_to_b = || {
            if store.try_exists().unwrap() {
                fs::rename(&store, &node_a).unwrap();
            }
            assert!(!store.try_exists().unwrap());
        };

        switch_to_b();
        let (status, body) = send().await;
        assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body["ok"], false);
        assert_eq!(body["error"], "admission_pending");
        assert_eq!(count_audits().await.unwrap(), 0);
        let unchanged = obligation().await.unwrap().unwrap();
        assert_eq!(unchanged.opened_at, pending.opened_at);
        assert_eq!(unchanged.request_hash, pending.request_hash);
        assert_eq!(unchanged.admission, "admitting");
        assert!(unchanged.admission_result.is_none());

        fs::rename(&node_a, &store).unwrap();
        assert_eq!(fs::read(&receipt).unwrap(), original);
        let settled = send().await;
        assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
        assert_eq!(count_audits().await.unwrap(), 1);
        let admitted = obligation().await.unwrap().unwrap();
        assert_eq!(admitted.admission, "admitted");
        assert_eq!(
            admitted.admission_result,
            Some(json!({"status": settled.0.as_u16(), "body": settled.1}))
        );

        switch_to_b();
        settled
    }

    #[cfg(unix)]
    pub(super) async fn deliver_with_probe(
        app: &Router,
        agent: &str,
        enabled: bool,
        probe: super::DeliveryProbe,
        body: &Value,
    ) -> (StatusCode, Value) {
        let body = body.to_string();
        super::ADMISSION_ENABLED_FOR_TEST
            .scope(
                enabled,
                super::DELIVERY_PROBE_FOR_TEST.scope(probe, deliver(app, agent, &body)),
            )
            .await
    }

    #[cfg(unix)]
    pub(super) async fn imsg_reply_obligation_count(pool: &sqlx::PgPool) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM imsg_reply_obligations")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    pub(super) async fn get(app: &Router, uri: &str) -> (StatusCode, Value) {
        let request = Request::builder()
            .uri(uri)
            .body(Body::empty())
            .expect("request");
        let response = app.clone().oneshot(request).await.expect("response");
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    pub(super) async fn post(app: &Router, uri: &str, body: &str) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header("content-type", "application/json")
            .extension(crate::server::routes::auth::loopback_peer())
            .body(Body::from(body.to_string()))
            .expect("request");
        let response = app.clone().oneshot(request).await.expect("response");
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    #[cfg(unix)]
    pub(super) async fn assert_busy_tui_delivery_audit() {
        use adk_discord::services::discord::adk_session::build_namespaced_session_key;

        use crate::db::test_postgres_db::TestPostgresDb;
        use crate::services::discord::health::{InjectPane, queue_texts, register_inject_runtime};
        use crate::services::provider::ProviderKind;

        let _root = crate::config::TestRuntimeRootGuard::new();
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        let agents = [
            ("inject-on", 6_245_121_u64, "external"),
            ("inject-off", 6_245_122, "off"),
            ("inject-menu", 6_245_123, "external"),
            ("inject-unconfirmed", 6_245_124, "external"),
        ];
        let channels = agents.map(|(_, channel, _)| channel);
        for (agent, channel, _) in agents {
            let seed = crate::db::agents::insert_agent_channels_for_tests;
            seed(&pool, agent, Some(&channel.to_string()), None).await;
        }
        let registry = Arc::new(HealthRegistry::new());
        let shared = register_inject_runtime(&registry, &channels, Some(pool.clone())).await;
        let [on, off, menu, unconfirmed] = agents.map(|(_, ch, mode)| InjectPane::new(ch, mode));
        // The A-plan reads the pane once before its paste, so this veto now comes from a menu.
        menu.menu();
        unconfirmed.set("fail_paste", "");
        let session_key =
            build_namespaced_session_key(&shared.token_hash, &ProviderKind::Claude, &on.session());
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id)
             VALUES ($1, 'claude', 'turn_active', 'discord_channel', $2, $3)",
        )
        .bind(&session_key)
        .bind(&shared.token_hash)
        .bind(channels[0].to_string())
        .execute(&pool)
        .await
        .unwrap();

        // Fail the first pane audit once, then both attempts for the next queued delivery.
        sqlx::raw_sql(
            "CREATE SEQUENCE turn_audit_attempt;
             CREATE FUNCTION reject_turn_audit() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 IF NEW.action = 'inject' AND nextval('turn_audit_attempt') IN (1, 3, 4) THEN
                     RAISE EXCEPTION 'transient audit insert failure' USING ERRCODE = '40001';
                 END IF;
                 RETURN NEW;
             END; $$;
             CREATE TRIGGER reject_turn_audit BEFORE INSERT ON audit_logs
             FOR EACH ROW EXECUTE FUNCTION reject_turn_audit();",
        )
        .execute(&pool)
        .await
        .unwrap();

        let token = "turn-deliver-test-server-token";
        let claimed_agent = "turn-deliver-claimed-agent";
        let text = "turn-deliver-private-input";
        let mut config = crate::config::Config::default();
        config.server.auth_token = Some(token.into());
        let origin = format!("http://127.0.0.1:{}", config.server.port);
        let app = router_with(config, Some(pool.clone()), Some(registry));

        let input = json!({"text": text, "author_discord_user_id": "200", "source": "imessage"});
        let mut observed = Vec::new();
        for ((agent, channel, _), pane) in agents.iter().zip([&on, &off, &menu, &unconfirmed]) {
            let request = Request::builder()
                .method(Method::POST)
                .uri(format!("/agents/{agent}/turn/deliver"))
                .header("content-type", "application/json")
                .header("x-agent-id", claimed_agent)
                .extension(crate::server::routes::auth::loopback_peer());
            let request = if *channel == channels[1] {
                request.header("origin", origin.as_str())
            } else {
                request.header("authorization", format!("Bearer {token}"))
            };
            let (status, body) =
                answer(&app, request.body(Body::from(input.to_string())).unwrap()).await;
            if *channel == channels[1] {
                let audits: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM audit_logs WHERE detail->>'channel_id' = $1",
                )
                .bind(channel.to_string())
                .fetch_one(&pool)
                .await
                .unwrap();
                assert_eq!(audits, 0, "the next request must flush this deferred audit");
            }
            let field = |name: &str| match body.get(name) {
                None => "-".to_string(),
                Some(value) => value.as_str().unwrap_or("null").to_string(),
            };
            let queued = queue_texts(&shared, *channel).await.len();
            // A queued reply names a fresh reservation id on this channel.
            let prefix = format!("discord:{channel}:");
            let turn = field("turn_id");
            let turn = if turn.starts_with(&prefix) {
                format!("{prefix}*")
            } else {
                turn
            };
            observed.push(format!(
                "{agent}: {} {} turn={turn} reason={} veto={} detail={} keys={:?} tmux={} queued={queued}",
                status.as_u16(),
                field("delivery"),
                field("reason"),
                field("inject_veto"),
                field("detail"),
                pane.keys(),
                pane.tmux_calls() > 0,
            ));
        }
        assert_eq!(
            observed,
            [
                "inject-on: 200 injected turn=null reason=null veto=- detail=- keys=[\"paste-buffer\", \"send-keys\"] tmux=true queued=0",
                "inject-off: 200 queued turn=discord:6245122:* reason=external_turn_active veto=- detail=- keys=[] tmux=false queued=1",
                "inject-menu: 200 queued turn=discord:6245123:* reason=handed_back veto=modal detail=- keys=[] tmux=true queued=1",
                "inject-unconfirmed: 200 unconfirmed turn=null reason=inject_unconfirmed veto=- detail=paste_failed keys=[] tmux=true queued=0",
            ]
        );
        assert!(on.transcript_recorded_the_paste());
        let alerts = crate::services::observability::events::recent(10_000);
        let alerted = |channel: u64| {
            alerts.iter().any(|event| {
                event.event_type == "busy_inject_unconfirmed" && event.channel_id == Some(channel)
            })
        };
        assert_eq!(channels.map(alerted), [false, false, false, true]);

        let rows: Vec<(String, String, String, String, Value)> = sqlx::query_as(
            "SELECT entity_type, entity_id, action, actor, detail FROM audit_logs ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            rows.iter()
                .filter(|(_, _, _, _, detail)| detail["outcome"] == "injected")
                .count(),
            1,
            "confirmed pane injection must produce one audit row"
        );
        let [on_channel, off_channel, menu_channel, _] = channels.map(|id| id.to_string());
        let expected = [
            (
                "session",
                &session_key,
                "api:server-admin",
                &on_channel,
                "injected",
            ),
            (
                "channel",
                &off_channel,
                "api:unauthenticated",
                &off_channel,
                "queued",
            ),
            (
                "channel",
                &menu_channel,
                "api:server-admin",
                &menu_channel,
                "queued",
            ),
        ];
        assert_eq!(rows.len(), expected.len());
        for (
            (entity_type, entity_id, action, actor, detail),
            (kind, id, caller, channel, outcome),
        ) in rows.iter().zip(expected)
        {
            assert_eq!(
                (
                    entity_type.as_str(),
                    entity_id,
                    action.as_str(),
                    actor.as_str()
                ),
                (kind, id, "inject", caller)
            );
            let mut expected = json!({"channel_id": channel, "outcome": outcome});
            if kind == "session" {
                expected["session_key"] = json!(id);
            }
            if caller == "api:unauthenticated" {
                expected["auth_strength"] = json!("none");
            }
            let mut detail = detail.clone();
            let audit_id = detail.as_object_mut().unwrap().remove("audit_id").unwrap();
            assert!(uuid::Uuid::parse_str(audit_id.as_str().unwrap()).is_ok());
            assert_eq!(detail, expected);
            let detail = detail.to_string();
            for secret in [text, token, claimed_agent] {
                assert!(!detail.contains(secret));
            }
        }
        drop(app);
        pool.close().await;
        pg_db.drop().await;
    }

    fn body(author: Value) -> String {
        json!({"text": "status?", "author_discord_user_id": author}).to_string()
    }

    #[tokio::test]
    async fn malformed_input_is_rejected_before_any_lookup() {
        let app = router(None, None);
        let long_origin = "x".repeat(257);
        #[rustfmt::skip]
        let cases = [
            (json!({"text": "hi"}).to_string(), "invalid_body"),
            (body(json!(42)), "invalid_body"),
            (body(json!("")), "invalid_author_id"),
            (body(json!("0")), "invalid_author_id"),
            (body(json!("-42")), "invalid_author_id"),
            (body(json!("+42")), "invalid_author_id"),
            (body(json!(" 42")), "invalid_author_id"),
            (body(json!("042")), "invalid_author_id"),
            (body(json!("18446744073709551616")), "invalid_author_id"),
            (json!({"text": "hi", "author_discord_user_id": "42", "origin_id": long_origin}).to_string(), "origin_id_too_long"),
        ];
        for (payload, error) in cases {
            let (status, response) = deliver(&app, "agent", &payload).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{payload}");
            assert_eq!(response["error"], error, "{payload}");
        }
        let (status, _) = deliver(&app, "agent", &body(json!("18446744073709551615"))).await;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "valid input stops at the missing pool"
        );
    }

    /// A delivery from `peer` (none: no socket) with extra headers.
    fn delivery_from(peer: Option<&str>, headers: &[(&str, &str)], body: Body) -> Request<Body> {
        let mut request = Request::builder()
            .method(Method::POST)
            .uri("/agents/agent/turn/deliver")
            .header("content-type", "application/json");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        if let Some(peer) = peer {
            let peer: std::net::SocketAddr = peer.parse().expect("peer");
            request = request.extension(axum::extract::ConnectInfo(peer));
        }
        request.body(body).expect("request")
    }

    async fn answer(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
        let response = app.clone().oneshot(request).await.expect("response");
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    #[tokio::test]
    async fn a_refused_caller_is_answered_before_its_body_is_read() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let app = router(None, None);
        for (peer, headers) in [
            (Some("100.64.0.11:50000"), vec![]),
            (None, vec![]),
            (
                Some("127.0.0.1:50000"),
                vec![("origin", "https://evil.example")],
            ),
        ] {
            let polls = Arc::new(AtomicUsize::new(0));
            let counter = polls.clone();
            // Read, this body would fail as invalid JSON; a refusal must come without reading it.
            let body = Body::from_stream(futures::stream::once(async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"not json"))
            }));
            let (status, response) = answer(&app, delivery_from(peer, &headers, body)).await;
            assert_eq!(
                (
                    status,
                    response["error"].as_str(),
                    polls.load(Ordering::SeqCst)
                ),
                (StatusCode::FORBIDDEN, Some("caller_not_allowed"), 0),
                "{peer:?} {headers:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_tailnet_peer_needs_the_server_token() {
        let mut config = crate::config::Config::default();
        config.server.auth_token = Some("server-token".into());
        let app = router_with(config, None, None);
        let peer = Some("100.64.0.11:50000");
        #[rustfmt::skip]
        let cases = [
            ("Bearer server-token", StatusCode::SERVICE_UNAVAILABLE, "postgres pool unavailable"),
            ("Bearer other-token", StatusCode::UNAUTHORIZED, "unauthorized"),
        ];
        for (authorization, status, error) in cases {
            let headers = [("authorization", authorization)];
            let request = delivery_from(peer, &headers, Body::from(body(json!("42"))));
            let (actual, response) = answer(&app, request).await;
            assert_eq!(
                (actual, response["error"].as_str()),
                (status, Some(error)),
                "{authorization}"
            );
        }
    }
}

#[cfg(test)]
mod pg_tests;

#[cfg(all(test, unix))]
mod agy_input_pg_tests;

#[cfg(all(test, unix))]
mod legacy_origin_tests;
