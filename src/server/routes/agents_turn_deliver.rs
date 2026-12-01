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
use super::agents_turn_target::{AgentTurnTarget, resolve_agent_turn_target};
use super::auth::HumanInputCaller;
use crate::domain::human_input::{HumanInputDelivery, HumanInputError};
use crate::services::discord::health::{
    HealthRegistry, HumanInputRequest, ThreadTurnRuntime, deliver_human_input, deliver_with_reply,
    preflight_human_input,
};
use crate::services::imsg_reply;

pub(super) mod agy_input;
mod legacy_origin;
mod origin_admission;

const MAX_ORIGIN_ID_LEN: usize = 256;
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

macro_rules! __adk_probe_item_47_1 {
    ($__vis0:vis) => {
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Default)]
$__vis0 struct DeliveryProbe {
    pub calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub entered: Option<std::sync::Arc<tokio::sync::Notify>>,
    pub release: Option<std::sync::Arc<tokio::sync::Notify>>,
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_47_1!(pub(crate));
#[cfg(feature = "test-support")]
__adk_probe_item_47_1!(pub);

macro_rules! __adk_probe_item_54_1 {
    ($__vis0:vis, $__vis1:vis) => {
#[cfg(any(test, feature = "test-support"))]
tokio::task_local! {
    $__vis0 static ADMISSION_ENABLED_FOR_TEST: bool;
    $__vis1 static DELIVERY_PROBE_FOR_TEST: DeliveryProbe;
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_54_1!(pub(super), pub(crate));
#[cfg(feature = "test-support")]
__adk_probe_item_54_1!(pub, pub);

fn admission_enabled() -> bool {
    #[cfg(any(test, feature = "test-support"))]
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
    #[cfg(any(test, feature = "test-support"))]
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

fn failure(status: StatusCode, error: &str) -> RouteResponse {
    (status, Json(json!({"ok": false, "error": error})))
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
    _caller: HumanInputCaller,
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
    if let Some(selection) = imsg_reply::agy_input::selected(&target.provider, channel_id) {
        return agy_input::deliver(
            pool,
            (registry, &target),
            selection,
            request,
            (&id, raw_origin.as_deref(), notice.as_deref()),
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
            return legacy_origin::deliver(
                pool,
                (registry, thread.as_ref()),
                &input,
                request,
                notice.as_deref(),
            )
            .await;
        }
        let reply = imsg_reply::ReplyObligation::new(pool.clone(), origin_id);
        origin_admission::deliver(
            pool,
            (registry, thread.as_ref()),
            &input,
            request,
            notice.as_deref(),
            reply,
        )
        .await
    } else {
        let identity = format!("request:{}", uuid::Uuid::new_v4());
        let result = super::imessage_input_notice::delivered(
            pool,
            channel_id,
            &identity,
            notice.as_deref(),
            deliver_without_origin(registry, thread.as_ref(), request).await,
        )
        .await;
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

async fn deliver_without_origin(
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

macro_rules! __adk_probe_item_344_1 {
    ($__vis0:vis) => {
$__vis0 fn delivery_response(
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
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_344_1!();
#[cfg(feature = "test-support")]
__adk_probe_item_344_1!(pub);

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", macro_export)]
macro_rules! __adk_upper_server_routes_agents_turn_deliver_tests {
    () => {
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
        let engine = crate::ke_engine_test_host::policy_engine(&config).expect("policy engine");
        let broadcast_tx = crate::eventbus::new_broadcast();
        let batch_buffer = crate::eventbus::spawn_batch_flusher(broadcast_tx.clone());
        let state = AppState {
            pg_pool,
            engine,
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

    fn body(author: Value) -> String {
        json!({"text": "status?", "author_discord_user_id": author}).to_string()
    }

    #[tokio::test]
    async fn malformed_input_is_rejected_before_any_lookup() {
        let app = router(None, None);
        let long_origin = "x".repeat(257);
        #[rustfmt::skip]
        let cases = [
            ("not json".to_string(), "invalid_body"),
            (json!({"text": "hi"}).to_string(), "invalid_body"),
            (body(json!(42)), "invalid_body"),
            (json!({"text": "  ", "author_discord_user_id": "42"}).to_string(), "text_required"),
            (body(json!("")), "invalid_author_id"),
            (body(json!("abc")), "invalid_author_id"),
            (body(json!("0")), "invalid_author_id"),
            (body(json!("-42")), "invalid_author_id"),
            (body(json!("+42")), "invalid_author_id"),
            (body(json!(" 42")), "invalid_author_id"),
            (body(json!("042")), "invalid_author_id"),
            (body(json!("4.2e1")), "invalid_author_id"),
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
            (Some("100.71.169.10:50000"), vec![]),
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
    async fn only_a_native_local_process_reaches_the_lookup_without_a_token() {
        let app = router(None, None);
        let port = crate::config::Config::default().server.port;
        let own_origin = format!("http://127.0.0.1:{port}");
        let refused = Some("caller_not_allowed");
        let looked_up = Some("postgres pool unavailable");
        type Case<'a> = (
            Option<&'a str>,
            Vec<(&'a str, &'a str)>,
            StatusCode,
            Option<&'a str>,
        );
        #[rustfmt::skip]
        let cases: Vec<Case> = vec![
            (Some("127.0.0.1:50000"), vec![], StatusCode::SERVICE_UNAVAILABLE, looked_up),
            (Some("[::1]:50000"), vec![], StatusCode::SERVICE_UNAVAILABLE, looked_up),
            (Some("[::ffff:127.0.0.1]:50000"), vec![], StatusCode::SERVICE_UNAVAILABLE, looked_up),
            (Some("127.0.0.1:50000"), vec![("origin", own_origin.as_str())], StatusCode::SERVICE_UNAVAILABLE, looked_up),
            (Some("127.0.0.1:50000"), vec![("sec-fetch-site", "same-origin")], StatusCode::SERVICE_UNAVAILABLE, looked_up),
            (Some("127.0.0.1:50000"), vec![("sec-fetch-site", "none")], StatusCode::SERVICE_UNAVAILABLE, looked_up),
            (Some("127.0.0.1:50000"), vec![("origin", "https://evil.example")], StatusCode::FORBIDDEN, refused),
            (Some("127.0.0.1:50000"), vec![("origin", "null")], StatusCode::FORBIDDEN, refused),
            (Some("127.0.0.1:50000"), vec![("origin", "http://localhost:5173")], StatusCode::FORBIDDEN, refused),
            (Some("127.0.0.1:50000"), vec![("sec-fetch-site", "cross-site")], StatusCode::FORBIDDEN, refused),
            (Some("127.0.0.1:50000"), vec![("sec-fetch-site", "same-site")], StatusCode::FORBIDDEN, refused),
            (Some("127.0.0.1:50000"), vec![("x-forwarded-for", "100.71.169.10")], StatusCode::FORBIDDEN, refused),
            (Some("127.0.0.1:50000"), vec![("forwarded", "for=100.71.169.10")], StatusCode::FORBIDDEN, refused),
            (Some("100.71.169.10:50000"), vec![], StatusCode::FORBIDDEN, refused),
            (Some("192.168.0.5:50000"), vec![], StatusCode::FORBIDDEN, refused),
            (Some("8.8.8.8:50000"), vec![], StatusCode::FORBIDDEN, refused),
            (None, vec![], StatusCode::FORBIDDEN, refused),
        ];
        for (peer, headers, status, error) in cases {
            let request = delivery_from(peer, &headers, Body::from(body(json!("42"))));
            let (actual, response) = answer(&app, request).await;
            assert_eq!(
                (actual, response["error"].as_str()),
                (status, error),
                "{peer:?} {headers:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_tailnet_peer_needs_the_server_token() {
        let mut config = crate::config::Config::default();
        config.server.auth_token = Some("server-token".into());
        let app = router_with(config, None, None);
        let peer = Some("100.71.169.10:50000");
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
    };
}
#[cfg(test)]
__adk_upper_server_routes_agents_turn_deliver_tests!();

#[cfg(test)]
mod pg_tests;

#[cfg(all(test, unix))]
mod agy_input_pg_tests;

#[cfg(all(test, unix))]
mod legacy_origin_tests;
