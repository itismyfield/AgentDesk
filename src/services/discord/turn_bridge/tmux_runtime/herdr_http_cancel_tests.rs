//! A non-forced cancel through the production router takes a live Herdr turn's own `/stop` on the
//! token it judged, and completes nothing; every other turn and any forced cancel keep their path.
use super::*;
use crate::services::discord::commands::stop::{remote_cancel_reply, run_slash_stop};
use crate::services::discord::turn_bridge::tmux_runtime::judged_stop_test_support::AFTER_HERDR_JUDGE;
use crate::services::provider::cancel_token_claude_interrupt::HERDR_CANCEL_OVERRIDE;
use axum::http::StatusCode;
use serde_json::Value;

const AUTH: &str = "herdr-http-cancel-token";
const NODE_ID: &str = "mini-http";

/// The production router's cancel of `channel` on a runtime serving `case`'s provider.
async fn cancel_on(case: &Case, channel: u64, force: bool, forwarded: bool) -> (StatusCode, Value) {
    let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
    registry
        .register(case.provider.as_str().into(), case.shared.clone())
        .await;
    let mut config = crate::config::Config::default();
    config.server.auth_token = Some(AUTH.into());
    let pool = case.shared.pg_pool.clone();
    let app = crate::server::routes::cancel_route_test_app(config, pool, Some(registry), NODE_ID);
    let bearer = format!("Bearer {AUTH}");
    let mut headers = vec![("authorization", bearer.as_str())];
    if forwarded {
        headers.extend([
            ("x-agentdesk-forwarded-by", "gw"),
            ("x-agentdesk-session-owner", NODE_ID),
        ]);
    }
    let (uri, body) = (format!("/turns/{channel}/cancel"), json!({"force": force}));
    crate::server::routes::cancel_route_test_post(&app, &uri, &headers, &body.to_string()).await
}

async fn cancel(case: &Case, force: bool, forwarded: bool) -> (StatusCode, Value) {
    cancel_on(case, case.channel.get(), force, forwarded).await
}

async fn stop_agent(case: &Case, agent: &str) -> (StatusCode, Value) {
    let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
    registry
        .register(case.provider.as_str().into(), case.shared.clone())
        .await;
    let mut config = crate::config::Config::default();
    config.server.auth_token = Some(AUTH.into());
    let pool = case.shared.pg_pool.clone();
    let app = crate::server::routes::cancel_route_test_app(config, pool, Some(registry), NODE_ID);
    let bearer = format!("Bearer {AUTH}");
    let uri = format!("/agents/{agent}/turn/stop");
    let headers = [("authorization", bearer.as_str())];
    crate::server::routes::cancel_route_test_post(&app, &uri, &headers, "{}").await
}

async fn bind_agent(case: &Case, pool: &sqlx::PgPool, agent: &str) {
    sqlx::query("INSERT INTO agents (id, name, provider) VALUES ($1, $1, $2)")
        .bind(agent)
        .bind(case.provider.as_str())
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE sessions SET agent_id = $1, thread_channel_id = $2, last_heartbeat = NOW(), active_turn_nonce = $3 WHERE channel_id = $2")
        .bind(agent)
        .bind(case.channel.to_string())
        .bind(case.token.turn_nonce())
        .execute(pool)
        .await
        .unwrap();
    if case.provider == ProviderKind::Claude {
        let state = case.token.herdr_interrupt_state().unwrap();
        let start = HerdrTurnStart::at_end_of(&case.record.execution_nonce, &case.path, None);
        assert!(state.record_turn_start(start));
    }
}

/// The holder fields and completion claims a Herdr cancel answers with.
fn claims(answer: &Value) -> Value {
    let keys = [
        "outcome",
        "intent",
        "delivery",
        "reason",
        "settlement",
        "effect_started",
        "turn_status",
        "turn_completed_at",
        "inflight_cleared",
        "dispatch_cancelled",
        "mailbox_foreground_free",
    ];
    let absent = || json!("<absent>");
    let field = |key: &str| {
        (
            key.to_owned(),
            answer.get(key).cloned().unwrap_or_else(absent),
        )
    };
    Value::Object(keys.into_iter().map(field).collect())
}

/// What a Herdr cancel claims for `intent`/`delivery`: a stop pending on the turn, never its end.
fn expected(intent: &str, delivery: &str, reason: Option<&str>) -> Value {
    let stopping = intent != "refused";
    json!({
        "outcome": "herdr",
        "intent": intent,
        "delivery": delivery,
        "reason": reason,
        "settlement": (intent == "recorded").then_some("host_owned"),
        "effect_started": delivery != "not_sent",
        "turn_status": if stopping { "stopping" } else { "refused" },
        "turn_completed_at": null,
        "inflight_cleared": false,
        "dispatch_cancelled": null,
        "mailbox_foreground_free": stopping.then_some(false),
    })
}

/// The session row's status and dispatch, which only the existing cancel's tail rewrites.
async fn row(case: &Case) -> (String, Option<String>) {
    let pool = case.shared.pg_pool.as_ref().unwrap();
    let row =
        sqlx::query_as("SELECT status, active_dispatch_id FROM sessions WHERE channel_id = $1")
            .bind(case.channel.to_string());
    row.fetch_one(pool).await.unwrap()
}

fn active_row() -> (String, Option<String>) {
    ("turn_active".into(), Some("dispatch-http".into()))
}

#[test]
fn herdr_agent_stop_refuses_a_successor_of_the_selected_turn_pg() {
    with_live(1030, true, |pool, root, runtime, provider, n| {
        let case = live(pool, root, runtime, provider, n);
        let _registry = case.rig.registry_on_this_thread();
        let agent = format!("agent-herdr-stop-{n}");
        runtime.block_on(bind_agent(&case, pool, &agent));
        let next = successor(&case);
        if case.provider == ProviderKind::Claude {
            let state = next.herdr_interrupt_state().unwrap();
            let start = HerdrTurnStart::at_end_of(&case.record.execution_nonce, &case.path, None);
            assert!(state.record_turn_start(start));
        }
        let (shared, provider, channel) =
            (case.shared.clone(), case.provider.clone(), case.channel);
        let started = next.clone();
        let step = async move {
            crate::services::discord::mailbox_finish_turn(&shared, &provider, channel).await;
            let start = crate::services::discord::mailbox_try_start_turn;
            let message = MessageId::new(channel.get() + 2);
            assert!(start(&shared, channel, started, UserId::new(7), message).await);
        };
        AFTER_HERDR_JUDGE.with_borrow_mut(|after| *after = Some(Box::pin(step)));
        let (status, answer) = runtime.block_on(stop_agent(&case, &agent));
        assert!(
            AFTER_HERDR_JUDGE.with_borrow_mut(Option::take).is_none(),
            "successor starts after the route's selection"
        );
        assert_eq!(status, StatusCode::CONFLICT, "{answer}");
        assert_eq!(
            (case.escapes(), intent(&next), intent(&case.token)),
            (0, false, false)
        );
        assert_eq!(runtime.block_on(row(&case)), active_row());
    });
}

fn intent(token: &CancelToken) -> bool {
    let state = token.herdr_interrupt_state();
    state.is_some_and(|state| state.user_stop.load(Ordering::SeqCst))
}

/// A live Herdr turn whose session row is the channel's active, dispatched turn on this node.
fn live(
    pool: &sqlx::PgPool,
    root: &Path,
    rt: &tokio::runtime::Runtime,
    p: ProviderKind,
    n: u64,
) -> Case {
    let case = rt.block_on(Case::new(make, pool, root, p, n));
    let update = sqlx::query("UPDATE sessions SET status = 'turn_active', instance_id = $2, active_dispatch_id = 'dispatch-http' WHERE channel_id = $1")
        .bind(case.channel.to_string())
        .bind(NODE_ID);
    rt.block_on(update.execute(pool)).unwrap();
    case
}

/// One live turn per provider on channels no other stop test touches; `tmux_free` when no cancel
/// may fall to the tmux host.
fn with_live(
    first: u64,
    tmux_free: bool,
    mut check: impl FnMut(&sqlx::PgPool, &Path, &tokio::runtime::Runtime, ProviderKind, u64),
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let fx = Fixture::new();
    let _dedupe = dedupe::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _switch = Switch::on();
    let root = tempfile::tempdir().unwrap();
    let _log = TestBindingRoot::enter(Some(root.path()));
    let db = runtime.block_on(crate::db::auto_queue::test_support::TestPostgresDb::create());
    let pool = runtime.block_on(db.connect_and_migrate());
    for (n, provider) in [ProviderKind::Claude, ProviderKind::Codex]
        .into_iter()
        .enumerate()
    {
        check(
            &pool,
            root.path(),
            &runtime,
            provider,
            first + 10 * n as u64,
        );
    }
    assert!(
        !tmux_free || fx.take_calls().is_empty(),
        "a Herdr cancel makes no tmux call"
    );
    runtime.block_on(pool.close());
    runtime.block_on(db.drop());
}

async fn slash_stop(case: &Case) -> &'static str {
    let reply = run_slash_stop(&case.shared, &case.provider, case.channel).await;
    let text = reply.text();
    reply
        .finish(&case.shared, &case.provider, case.channel)
        .await;
    text
}

fn already() -> &'static str {
    HerdrStop::AlreadyRequested.reply()
}

// A cancel after `/stop`, or racing it, takes the same token's intent and write claim: one Escape.
#[test]
fn herdr_http_cancel_and_slash_stop_share_one_intent_and_one_escape_pg() {
    with_live(900, true, |pool, root, runtime, provider, n| {
        {
            let case = live(pool, root, runtime, provider.clone(), n);
            let _registry = case.rig.registry_on_this_thread();
            assert_eq!(runtime.block_on(slash_stop(&case)), sent_reply());
            let (status, answer) = runtime.block_on(cancel(&case, false, false));
            assert_eq!(status, StatusCode::OK, "{answer}");
            let duplicate = expected("already_recorded", "not_sent", Some("duplicate"));
            assert_eq!(claims(&answer), duplicate);
            assert_eq!(case.escapes(), 1);
        }
        let case = live(pool, root, runtime, provider, n + 1);
        let _registry = case.rig.registry_on_this_thread();
        let (http, slash) = runtime
            .block_on(async { tokio::join!(cancel(&case, false, false), slash_stop(&case)) });
        let intents = (http.1["intent"].as_str(), slash == already());
        assert!(
            matches!(
                intents,
                (Some("recorded"), true) | (Some("already_recorded"), false)
            ),
            "one of the two records the intent: {intents:?} {}",
            http.1
        );
        assert_eq!((case.escapes(), intent(&case.token)), (1, true));
    });
}

fn sent_reply() -> &'static str {
    HerdrStop::Requested(HerdrDelivery::Sent).reply()
}

/// A successor turn on `case`'s pane, prepared as its own start leaves it.
fn successor(case: &Case) -> Arc<CancelToken> {
    let token = Arc::new(CancelToken::new());
    let observation = token.prepare_herdr_interrupt(case.provider.clone(), &case.owner);
    observation.submission.lock().unwrap().submission = HerdrSubmission::Submitted;
    if case.provider == ProviderKind::Codex {
        let meta = std::fs::metadata(&case.path).unwrap();
        let file = crate::services::tui_o::shadow::capture::file_identity(&meta);
        assert!(observation.record_turn_start(HerdrTurnStart {
            execution_nonce: case.record.execution_nonce.clone(),
            source: case.path.clone(),
            file: Some(file),
            offset: 0,
            submitted_at: None,
        }));
    }
    token
}
