//! Requests sent to a real actor over a real store: admission, scope, writes and reply freshness.

use axum::Json;
use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::writer::host::Readiness;
use crate::services::tui_o::writer::test_support::transition::*;
use crate::services::tui_o::writer::test_support::{CHANNEL, halt};
use crate::services::tui_o::writer::transition_cleanup::{Request, Termination};
use crate::services::tui_o::writer::transition_port::{
    Context, Operation, ScopeDigest, TransitionPort,
};
use chrono::Utc;
use std::sync::Arc;
use tokio::sync::watch;

/// The watches readiness reads, the caller's to move.
struct Watches {
    resumed: watch::Sender<bool>,
    stopping: watch::Sender<bool>,
}

impl Watches {
    fn new(resumed: bool, stopping: bool) -> Self {
        let (resumed, stopping) = (watch::channel(resumed).0, watch::channel(stopping).0);
        Self { resumed, stopping }
    }

    fn host(
        &self,
        ready: &Arc<Readiness>,
        gate: &Arc<OwnershipGate>,
        port: &TransitionPort,
    ) -> impl Drop + use<> {
        let watched = (self.resumed.subscribe(), self.stopping.subscribe());
        ready.host_port_for_test(CHANNEL, gate, port.clone(), watched)
    }
}

type Answer = (StatusCode, Json<Value>);

fn refused(status: StatusCode, result: &str, detail: &str) -> Answer {
    (
        status,
        Json(json!({"ok": false, "result": result, "detail": detail})),
    )
}

/// Sends the operation to the channel's running actor and answers with its reply only while the
/// run it went to is still the channel's current one.
async fn send(
    readiness: &Readiness,
    channel: u64,
    context: Context,
    operation: Operation,
) -> Answer {
    let done = match operation {
        Operation::Inspect(_) => "inspected",
        Operation::Apply(..) | Operation::AutomaticApply(..) => "applied",
    };
    let Some(port) = readiness.transition(channel) else {
        let detail = "the channel's writer takes no request now";
        return refused(StatusCode::CONFLICT, "actor_unavailable", detail);
    };
    let reply = match port.request(operation, context).await {
        Ok(reply) => reply,
        Err(detail) => return refused(StatusCode::BAD_GATEWAY, "reply_lost", &detail),
    };
    let consumed = readiness.with_transition_reply(channel, &port, reply, |reply| {
        let ok = reply.refused.is_none();
        let result = if ok { done } else { "actor_refused" };
        let status = if ok {
            StatusCode::OK
        } else {
            StatusCode::CONFLICT
        };
        (status, json!({"ok": ok, "result": result, "reply": reply}))
    });
    // Sent already, so a run no longer current or ready is a stale reply, never an unsent one.
    match consumed {
        Ok((status, answer)) => (status, Json(answer)),
        Err(_) => refused(
            StatusCode::CONFLICT,
            "stale_actor_reply",
            "the run that replied is no longer current and ready",
        ),
    }
}

#[cfg(unix)]
mod pg {
    use super::*;
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::db::dispatched_sessions::hosted_execution::test_support::record;
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLocation, HostedOwner, HostedState,
    };
    use crate::services::discord::health::o_transition::{Target, resolve_context};
    use crate::services::discord::host_teardown_fixture_test_host::runtime;
    use crate::services::session_host::herdr_socket_rig_tests::{
        HerdrRig, KEY, NODE, PANE, SESSION,
    };
    use crate::services::tui_o::writer::host::process_readiness;
    use crate::services::tui_prompt_dedupe::binding_context::{
        BindingContext, PreparedIncarnation,
    };

    const KEY_OF_ROW: &str = "claude/hrot-c1/mac-mini:row";

    async fn inspect(
        registry: &crate::services::discord::health::HealthRegistry,
        pool: &sqlx::PgPool,
        ready: &Readiness,
        request: Request,
        nonce: &str,
    ) -> (StatusCode, Value) {
        let target = Target {
            channel: request.channel,
            session_key: KEY_OF_ROW.into(),
            nonce: nonce.into(),
        };
        let context = match resolve_context(registry, pool, &target).await {
            Ok(context) => context,
            Err(detail) => {
                let (status, Json(answer)) = refused(StatusCode::CONFLICT, "refused", &detail);
                return (status, answer);
            }
        };
        let (status, Json(answer)) =
            send(ready, request.channel, context, Operation::Inspect(request)).await;
        (status, answer)
    }

    async fn store(pool: &sqlx::PgPool, owner: &HostedOwner, record: &Value) {
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id, hosted_execution)
             VALUES ($1, $2, 'idle', 'discord_channel', $3, $4, $5)
             ON CONFLICT (session_key) DO UPDATE SET provider = $2, discord_token_hash = $3, channel_id = $4, hosted_execution = $5",
        )
        .bind(KEY_OF_ROW)
        .bind(&owner.provider)
        .bind(&owner.discord_token_hash)
        .bind(&owner.channel_id)
        .bind(record)
        .execute(pool)
        .await
        .unwrap();
    }

    // Applying through the real row's context retires only its approved scope and keeps the hop
    // beyond that cutoff untouched.
    #[test]
    fn transition_apply_retires_only_the_scope_its_inspect_approved_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let threaded = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        threaded.block_on(async {
            let chain = chain(2);
            let _current = chain.current();
            let actor = run(&chain);
            settle(&chain).await;
            let rig = HerdrRig::start();
            let _endpoints = rig.registry_on_this_thread();
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            let (shared, registry) = runtime(&pool).await;
            let root = crate::config::runtime_root().unwrap().display().to_string();
            let nonce = uuid::Uuid::new_v4().simple().to_string();
            PreparedIncarnation::create(BindingContext {
                schema: 1,
                provider: "claude".into(),
                created_at: Utc::now(),
                execution_nonce: nonce.clone(),
                tmux_session: chain.pane.clone(),
                channel_id: Some(CHANNEL),
                owner_runtime_root: root.clone(),
                host: None,
                expected_native_session_id: None,
                launch_mode: "fresh".into(),
                provider_root: None,
                first_prompt_digest: None,
                source_policy: None,
                resume_start: None,
            })
            .unwrap();
            let marker =
                crate::services::tmux_common::session_temp_path(&chain.pane, "spawn_nonce");
            std::fs::write(&marker, &nonce).unwrap();
            let owner = HostedOwner {
                provider: "claude".into(),
                discord_token_hash: shared.token_hash_for_test().to_string(),
                channel_id: CHANNEL.to_string(),
                logical_key: chain.pane.clone(),
                owner_node: NODE.into(),
                runtime_root: root,
            };
            let mut bound = record(&owner, &nonce, HostedState::Bound);
            bound.location = Some(HostedLocation {
                host: "herdr".into(),
                execution_node: NODE.into(),
                endpoint_config_key: KEY.into(),
                socket_addr: rig.socket().display().to_string(),
                named_session: SESSION.into(),
                pane_id: PANE.into(),
            });
            store(&pool, &owner, &serde_json::to_value(bound).unwrap()).await;
            let (ready, watches) = (process_readiness(), Watches::new(true, false));
            let hosted = watches.host(&ready, &chain.harness.gate, &actor.port);
            let mut request = chain.request(JOB);
            request.cutoff = 2;
            if let Some(Termination::Confirmed(end)) = &mut request.termination {
                end.last_seq = 2;
            }
            let (status, shown) = inspect(&registry, &pool, &ready, request.clone(), &nonce).await;
            assert_eq!(status, StatusCode::OK, "[PA:inspect] {shown}");
            let hops = &shown["reply"]["scope"]["Ok"]["hops"];
            let listed = (hops.as_array().map(Vec::len), &hops[0]["key"]);
            assert_eq!(listed, (Some(1), &json!(chain.key(0))), "[PA:scope]");
            let digest = shown["reply"]["scope"]["Ok"]["digest"].as_str().unwrap();
            let digest = ScopeDigest::parse(digest).unwrap();
            let context = resolve_context(
                &registry,
                &pool,
                &Target {
                    channel: CHANNEL,
                    session_key: KEY_OF_ROW.into(),
                    nonce: nonce.clone(),
                },
            )
            .await
            .unwrap();
            let (outside, before) = (chain.cursor_file(1), chain.cursor_file(0));
            let (status, Json(answer)) =
                send(&ready, CHANNEL, context, Operation::Apply(request, digest)).await;
            assert_eq!(status, StatusCode::OK, "[PA:apply] {answer}");
            assert_ne!(chain.cursor_file(0), before, "[PA:in_scope_written]");
            let retired = (chain.cursor(0).retired, chain.audit(0));
            assert_eq!(retired, (true, Some(JOB.to_string())), "[PA:in_scope]");
            assert_eq!(chain.cursor_file(1), outside, "[PA:out_of_scope]");
            assert_eq!(chain.audit(1), None, "[PA:out_of_scope]");
            let _ = std::fs::remove_file(&marker);
            drop(hosted);
            halt(actor.stop, actor.task).await;
            pool.close().await;
            db.drop().await;
        });
    }
}
