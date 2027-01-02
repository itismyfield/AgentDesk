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
use super::auth::{HumanInputCaller, HumanSender};
use crate::domain::human_input::{HumanInputDelivery, HumanInputError};
use crate::services::agents::input_result::{MAX_ORIGIN_ID_LEN, validate_public_origin};
use crate::services::chat::status::{
    HealthRegistry, HumanInputRequest, ThreadTurnRuntime, deliver_human_input,
    preflight_human_input,
};
use crate::services::imsg_reply;
use crate::services::session_forwarding::{self as forwarding, AuditCaller};

pub(super) mod agy_input;
mod audit;
pub(super) mod card;
pub(super) mod channel;
mod origin_admission;

const MAX_SOURCE_LEN: usize = 64;
const DEVICE_SOURCE: &str = "phone";

fn reserved_device_source(source: &str) -> bool {
    matches!(
        source.to_ascii_lowercase().as_str(),
        "handoff"
            | "a2ui_card"
            | "decision"
            | "imessage"
            | "routine-runtime"
            | "agentdesk_restart_seed"
            | "agentdesk_effort_continue"
            | "permission_timeout"
            | "routing_transition"
            | "retained_input_notice"
            | "lifecycle_notifier"
            | "system"
    )
}

fn reserved_device_origin(origin: &str) -> bool {
    let lower = origin.trim().to_ascii_lowercase();
    [
        "a2ui:",
        "a2ui-retained:",
        "a2ui-modal:",
        "handoff:",
        "decision-result:",
        "dlg-wake:",
        "project-run:",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
}

#[derive(Debug, Deserialize)]
struct DeliverTurnInputBody {
    text: String,
    author_discord_user_id: String,
    channel_id: Option<String>,
    provider: Option<String>,
    source: Option<String>,
    origin_id: Option<String>,
    resend: Option<crate::services::chat::cards::receipt::ResendAttachments>,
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
    pub(crate) static DELIVERY_PROBE_FOR_TEST: DeliveryProbe;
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

fn bad_request(error: &str) -> RouteResponse {
    failure(StatusCode::BAD_REQUEST, error)
}

pub(super) fn refuse_decision_source(
    source: Option<&str>,
    metadata: Option<&Value>,
) -> Option<RouteResponse> {
    use crate::services::chat::decision_drain::{SOURCE_REFUSED, self_declared};
    if metadata.is_some_and(|v| v.get("imessage_channel").is_some()) {
        return Some(bad_request("reserved_channel"));
    }
    self_declared(source, metadata).then(|| bad_request(SOURCE_REFUSED))
}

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

pub async fn deliver_turn_input(
    caller: HumanSender,
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
    raw: Bytes,
) -> RouteResponse {
    deliver(caller, &state, &id, headers, &raw, None).await
}

async fn deliver(
    caller: HumanSender,
    state: &AppState,
    id: &str,
    headers: axum::http::HeaderMap,
    raw: &[u8],
    approval: Option<card::Approval<'_>>,
) -> RouteResponse {
    let Ok(body) = serde_json::from_slice::<DeliverTurnInputBody>(raw) else {
        return bad_request("invalid_body");
    };
    let requested_source = non_empty(body.source);
    if requested_source
        .as_ref()
        .is_some_and(|source| source.len() > MAX_SOURCE_LEN)
    {
        return bad_request("source_too_long");
    }
    let source = match caller {
        HumanSender::Device(_) => {
            if requested_source
                .as_deref()
                .is_some_and(reserved_device_source)
            {
                return failure(StatusCode::FORBIDDEN, "source_not_allowed");
            }
            DEVICE_SOURCE.to_string()
        }
        HumanSender::Local(_) => requested_source.unwrap_or_else(|| "external".to_string()),
    };
    let notice = super::imessage_input_notice::notice_line(Some(&source), &body.text);
    let not_echoed = |channel, reason: &str| {
        super::imessage_input_notice::not_echoed(notice.as_deref(), channel, "deliver", reason)
    };
    let text = body.text.trim();
    if text.is_empty() {
        not_echoed(0, "text_required");
        return bad_request("text_required");
    }
    let Some(author_id) = parse_author_id(&body.author_discord_user_id) else {
        not_echoed(0, "invalid_author_id");
        return bad_request("invalid_author_id");
    };
    if let HumanSender::Device(signed_owner) = caller
        && author_id != signed_owner
    {
        return failure(StatusCode::FORBIDDEN, "author_mismatch");
    }
    let handoff = source == "handoff";
    let raw_origin = body.origin_id;
    if let Err(error) = validate_public_origin(raw_origin.as_deref()) {
        not_echoed(0, error);
        return bad_request(error);
    }
    let origin_id = non_empty(raw_origin);
    if matches!(caller, HumanSender::Device(_)) && origin_id.is_none() {
        return bad_request("origin_id_required");
    }
    if matches!(caller, HumanSender::Device(_))
        && origin_id.as_deref().is_some_and(reserved_device_origin)
    {
        return bad_request("origin_id_reserved");
    }
    if origin_id
        .as_ref()
        .is_some_and(|origin| origin.len() > MAX_ORIGIN_ID_LEN)
    {
        not_echoed(0, "invalid_origin");
        return bad_request("origin_id_too_long");
    }
    let human_input = json!({"human_input": {
        "source": source,
        "origin_id": origin_id,
        "author_discord_user_id": author_id.to_string(),
    }});
    if let Some(refused) = refuse_decision_source(Some(&source), Some(&human_input)) {
        return refused;
    }

    let Some(pool) = state.pg_pool_ref() else {
        not_echoed(0, "pool_unavailable");
        return failure(StatusCode::SERVICE_UNAVAILABLE, "postgres pool unavailable");
    };
    if handoff
        && (caller != HumanSender::Local(HumanInputCaller::CompletedHandoff)
            || state.config.discord.owner_id != Some(author_id))
    {
        return failure(StatusCode::FORBIDDEN, "invalid_handoff");
    }
    let (context, payload): (_, Value);
    let approval = if approval.is_some() {
        approval
    } else if source == "a2ui_card" || handoff {
        context = forwarding::ForwardCallerContext::from(state);
        payload = match serde_json::from_slice(raw) {
            Ok(payload) => payload,
            Err(_) => return bad_request("invalid_body"),
        };
        match card::route(&context, pool, Some(&headers), id, &payload).await {
            Ok(parent) => {
                let local = context.cluster_instance_id.as_deref().unwrap_or_default();
                let question = |id: &str| id.starts_with("a2ui:a1157e12a1157e12");
                let claimed = payload["auto_continue"].is_string()
                    || payload["origin_id"].as_str().is_some_and(question);
                let card = claimed.then_some((local, &payload));
                Some(card::Approval { parent, card })
            }
            Err(response) => return response,
        }
    } else {
        None
    };
    let card_parent = approval.map(|approved| approved.parent);
    let provider_override = non_empty(body.provider);
    let channel_override = non_empty(body.channel_id);
    let target = match resolve_agent_turn_target(
        pool,
        state.health_registry.as_deref(),
        id,
        provider_override.as_deref(),
        channel_override.as_deref(),
    )
    .await
    {
        Ok(target) => target,
        Err(response) => {
            not_echoed(0, "invalid_target");
            return response;
        }
    };
    if card_parent.is_some_and(|parent| parent != target.logical_channel()) {
        return failure(StatusCode::CONFLICT, "card_parent_changed");
    }
    let channel_id = target.channel_id;
    let agy = origin_id.as_deref().and_then(|origin| {
        imsg_reply::agy_input::selected(&target.provider, channel_id, target.logical_channel())
            .map(|gate| (gate, origin))
    });
    let thread = &target.thread;
    let Some(registry) = state.health_registry.as_deref() else {
        not_echoed(channel_id, "runtime_unavailable");
        return failure(StatusCode::SERVICE_UNAVAILABLE, "runtime_unavailable");
    };

    let channel_name_hint = (thread.is_none()
        && !target.primary_channel.chars().all(|ch| ch.is_ascii_digit()))
    .then(|| target.primary_channel.clone());
    let mut request = HumanInputRequest {
        channel_id: crate::domain::ids::ChannelId::new(channel_id),
        provider: target.provider.clone(),
        text: text.to_string(),
        author_id,
        source: source.clone(),
        metadata: Some(human_input),
        channel_name_hint,
    };
    imsg_reply::audit_receipts::flush_originless(pool).await;
    let phone = matches!(caller, HumanSender::Device(_));
    let caller = AuditCaller::direct(
        caller == HumanSender::Local(HumanInputCaller::ServerToken) && !handoff,
        &headers,
    );
    let audit = audit::DeliveryAudit::new(pool, registry, &target, caller, phone);
    let resend = body
        .resend
        .filter(|_| source == "a2ui_card" && card_parent.is_some());
    let _handoff = if approval
        .and_then(|a| a.card)
        .is_some_and(|(_, card)| card["auto_continue"].is_string())
    {
        if let Some(metadata) = request.metadata.as_mut() {
            metadata["human_input"]["automatic"] = true.into();
        }
        Some(
            adk_runtime::services::session_transition::continuation_handoff(request.channel_id)
                .await,
        )
    } else {
        None
    };
    if let Some((gate, origin)) = agy {
        return agy_input::deliver(
            &audit,
            gate,
            request,
            (id, origin, notice.as_deref()),
            approval,
            resend,
        )
        .await;
    }
    if let Some(origin_id) = origin_id.as_deref() {
        let provider = request.provider.clone();
        let input = imsg_reply::AdmissionInput {
            origin_id,
            agent_id: id,
            provider: provider.as_str(),
            channel_id,
            author_id,
            source: &source,
            text,
        };
        origin_admission::deliver(&audit, &input, request, notice.as_deref(), approval, resend)
            .await
    } else {
        let identity = format!("request:{}", uuid::Uuid::new_v4());
        let asked_at = chrono::Utc::now();
        let delivered = deliver_without_origin(registry, thread.as_ref(), request).await;
        imsg_reply::admission::withdraw_question(pool, &source, channel_id, asked_at, &delivered)
            .await;
        let (result, entry) = audit
            .delivered(&identity, notice.as_deref(), delivered)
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

async fn deliver_without_origin(
    registry: &HealthRegistry,
    thread: Option<&ThreadTurnRuntime>,
    request: HumanInputRequest,
) -> Result<HumanInputDelivery, HumanInputError> {
    if let Some(thread) = thread {
        let prepared = registry
            .prepare_external_human_input_on(request, Some(thread))
            .await?;
        observed_execution(prepared).await
    } else {
        observed_execution(deliver_human_input(registry, request)).await
    }
}

pub(super) fn resume_status(
    (status, Json(reply)): RouteResponse,
    channel: &Value,
) -> (&'static str, Option<String>) {
    match reply["resume_status"].as_str() {
        Some("delivered") => return ("delivered", None),
        Some("failed") => return ("failed", None),
        _ => {}
    }
    let error = reply["code"].as_str().or(reply["error"].as_str());
    let destination = reply["ok"] == true && reply.get("channel_id") == Some(channel);
    let delivery = reply["delivery"].as_str();
    let accepted = matches!(delivery, Some("queued" | "started" | "injected"));
    if status == StatusCode::OK && accepted && destination {
        return ("delivered", None);
    }
    let uncertain = matches!(
        error,
        Some("session_forward_invalid_response" | "admission_settlement_failed")
    );
    if status.is_success() || uncertain || reply["may_have_delivered"] == true {
        return ("unconfirmed", None);
    }
    let code = error.filter(|v| v.bytes().all(|c| c.is_ascii_lowercase() || c == b'_'));
    ("failed", code.map(str::to_owned))
}

fn delivery_response(
    channel_id: u64,
    result: Result<HumanInputDelivery, HumanInputError>,
) -> RouteResponse {
    let channel = channel_id.to_string();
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
    use crate::services::chat::status::HealthRegistry;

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
        let state = state_with(config, pg_pool, health_registry);
        domains::runtime::router(state.clone()).with_state(state)
    }

    pub(super) fn state_with(
        config: crate::config::Config,
        pg_pool: Option<sqlx::PgPool>,
        health_registry: Option<Arc<HealthRegistry>>,
    ) -> AppState {
        let broadcast_tx = crate::eventbus::new_broadcast();
        let batch_buffer = crate::eventbus::spawn_batch_flusher(broadcast_tx.clone());
        AppState {
            pg_pool,
            config: Arc::new(config),
            broadcast_tx,
            batch_buffer,
            health_registry,
            cluster_instance_id: None,
        }
    }

    pub(super) async fn deliver(app: &Router, agent: &str, body: &str) -> (StatusCode, Value) {
        post(app, &format!("/agents/{agent}/turn/deliver"), body).await
    }

    pub(super) async fn retry_across_nodes<S, C>(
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
        let root = crate::config::runtime_root().unwrap();
        let store = root.join("runtime/turn_delivery_origin_audit");
        let node_a = root.join("node-a");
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
        probe: super::DeliveryProbe,
        body: &Value,
    ) -> (StatusCode, Value) {
        let body = body.to_string();
        super::DELIVERY_PROBE_FOR_TEST
            .scope(probe, deliver(app, agent, &body))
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
    pub(super) async fn assert_delivery_audit_survives_insert_failures() {
        use adk_chat::services::chat::adk_session::build_namespaced_session_key;

        use crate::db::test_postgres_db::TestPostgresDb;
        use crate::domain::provider::ProviderKind;
        use crate::services::chat::host_defer_gate::tests::map_channel;
        use crate::services::chat::status::{
            HostedReadyChannel, hold_busy_channel, queue_texts, register_inject_runtime,
            start_without_gateway, test_support::gateway_ready_for_tests,
        };

        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        let agents = [
            ("audit-started", 6_245_121_u64),
            ("audit-deferred", 6_245_122),
            ("audit-queued", 6_245_123),
        ];
        for (agent, channel) in agents {
            let seed = crate::db::agents::insert_agent_channels_for_tests;
            seed(&pool, agent, Some(&channel.to_string()), None).await;
        }
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        let mut runtimes = Vec::new();
        for (_, channel) in agents {
            runtimes.push(register_inject_runtime(&registry, &[channel], Some(pool.clone())).await);
        }
        let _gateway = gateway_ready_for_tests(&runtimes[0], &[agents[0].1]).await;
        start_without_gateway(agents[0].1);
        map_channel(&runtimes[0], agents[0].1.into(), agents[0].0).await;
        let _deferred = hold_busy_channel(&runtimes[1], agents[1].1).await;
        let _queued = hold_busy_channel(&runtimes[2], agents[2].1).await;
        let _hosted = HostedReadyChannel::claude_many(&agents.map(|(_, channel)| channel));
        let token_hash = &runtimes[0].token_hash;
        let session_key =
            build_namespaced_session_key(token_hash, &ProviderKind::Claude, "audit-started");
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id)
             VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3)",
        )
        .bind(&session_key)
        .bind(token_hash)
        .bind(agents[0].1.to_string())
        .execute(&pool)
        .await
        .unwrap();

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
        for ((agent, channel), shared) in agents.iter().zip(&runtimes) {
            let deferred = *channel == agents[1].1;
            let request = Request::builder()
                .method(Method::POST)
                .uri(format!("/agents/{agent}/turn/deliver"))
                .header("content-type", "application/json")
                .header("x-agent-id", claimed_agent)
                .extension(crate::server::routes::auth::loopback_peer());
            let request = if deferred {
                request.header("origin", origin.as_str())
            } else {
                request.header("authorization", format!("Bearer {token}"))
            };
            let (status, body) =
                answer(&app, request.body(Body::from(input.to_string())).unwrap()).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            if deferred {
                let audits: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM audit_logs WHERE detail->>'channel_id' = $1",
                )
                .bind(channel.to_string())
                .fetch_one(&pool)
                .await
                .unwrap();
                assert_eq!(audits, 0, "the next request must flush this deferred audit");
            }
            let turn = body["turn_id"].as_str().unwrap();
            assert!(turn.starts_with(&format!("discord:{channel}:")), "{body}");
            assert!(body.get("inject_veto").is_none(), "{body}");
            observed.push((
                body["delivery"].as_str().unwrap().to_string(),
                body["reason"].as_str().map(str::to_string),
                queue_texts(shared, *channel).await.len(),
            ));
        }
        assert_eq!(
            observed,
            [
                ("started".into(), None, 0),
                ("queued".into(), Some("accepted".into()), 1),
                ("queued".into(), Some("accepted".into()), 1),
            ]
        );

        let rows: Vec<(String, String, String, String, Value)> = sqlx::query_as(
            "SELECT entity_type, entity_id, action, actor, detail FROM audit_logs ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let callers = [
            ("started", "api:server-admin"),
            ("queued", "api:unverified:turn-deliver-claimed-agent"),
            ("queued", "api:server-admin"),
        ];
        assert_eq!(rows.len(), callers.len());
        for (
            ((entity_type, entity_id, action, actor, mut detail), (_, channel)),
            (outcome, caller),
        ) in rows.into_iter().zip(agents).zip(callers)
        {
            let channel = channel.to_string();
            let mut expected = json!({"channel_id": channel, "outcome": outcome});
            let entity = if outcome == "started" {
                expected["session_key"] = json!(session_key);
                ("session", &session_key)
            } else {
                ("channel", &channel)
            };
            assert_eq!(
                (
                    entity_type.as_str(),
                    &entity_id,
                    action.as_str(),
                    actor.as_str()
                ),
                (entity.0, entity.1, "inject", caller)
            );
            if caller != "api:server-admin" {
                expected["auth_strength"] = json!("none");
            }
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

#[test]
fn imessage_off_skips_runtime_preparation() {
    channel::start(None, || panic!("unexpected runtime preparation"));
}
