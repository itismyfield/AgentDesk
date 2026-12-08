//! A routine's pinned provider and model through the real start: the chosen channel, never
//! another provider's, and a mid-run PATCH that waits for the next claim.
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::routines::agent_executor::*;
use crate::services::routines::provider_choice::ProviderChoice;
use crate::services::routines::runtime::RoutineRunOutcome;
use crate::services::routines::store::RoutineStore;
use crate::services::routines::store::{NewRoutine, RoutinePatch};
use serde_json::json;
use std::sync::Arc;

/// Agents as (id, provider, primary, cc, cdx) channel columns.
type Agent<'a> = (
    &'a str,
    &'a str,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
);

async fn setup(agents: &[Agent<'_>]) -> (TestPostgresDb, sqlx::PgPool, RoutineStore) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for (id, provider, primary, cc, cdx) in agents {
        sqlx::query(
            "INSERT INTO agents(id,name,provider,discord_channel_id,discord_channel_cc,discord_channel_cdx)
             VALUES ($1,$1,$2,$3,$4,$5)",
        )
        .bind(id)
        .bind(provider)
        .bind(primary)
        .bind(cc)
        .bind(cdx)
        .execute(&pool)
        .await
        .unwrap();
    }
    let store =
        RoutineStore::new_with_timezone_and_checkpoint_limit(Arc::new(pool.clone()), "UTC", 262144);
    (db, pool, store)
}

async fn attach(
    store: &RoutineStore,
    agent: &str,
    strategy: &str,
    choice: ProviderChoice,
) -> String {
    let routine = NewRoutine {
        agent_id: Some(agent.into()),
        fallback_agent_id: None,
        max_retries: Some(0),
        script_ref: format!("{strategy}.js"),
        name: strategy.into(),
        status: None,
        execution_strategy: strategy.into(),
        schedule: None,
        next_due_at: None,
        checkpoint: None,
        discord_thread_id: None,
        timeout_secs: Some(1),
    };
    let routine = store.attach_routine_with_choice(routine, None, 3, &choice, None);
    routine.await.unwrap().id
}

fn choice(provider: &str, model: Option<&str>) -> ProviderChoice {
    ProviderChoice {
        provider: Some(provider.into()),
        model: model.map(str::to_string),
    }
}

async fn start(
    executor: &RoutineAgentExecutor,
    store: &RoutineStore,
    id: &str,
) -> RoutineRunOutcome {
    let claimed = store.claim_run_now(id).await.unwrap().unwrap();
    let run =
        executor.start_agent_run(store, claimed, "work".into(), None, None, None, None, false);
    run.await.unwrap()
}

provider_choice_tests! { root
use super::agent_executor_owner_input::settled_generation;
use crate::services::discord::health::routine_ports::build_routine_agent_executor;
use crate::services::discord::health::{HealthRegistry, register_bot_auth_for_tests};
use crate::services::engine_runtime::health_port::owner_input::OwnerInput;
use crate::services::routines::agent_executor::owner_hook_tests::OWNER;
use crate::services::turn_orchestrator::ChannelMailboxRegistry;
use serde_json::Value;

#[tokio::test]
async fn a_chosen_provider_and_model_reach_the_launch_on_that_providers_channel_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    settled_generation();
    let handle =
        ChannelMailboxRegistry::default().handle(poise::serenity_prelude::ChannelId::new(7272));
    let queue = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
    handle
        .v2_adopt(queue.join("routine-tests.json"), "routine-tests".into())
        .await
        .unwrap();
    let (db, pool, store) = setup(&[("pc", "codex", None, Some("7272"), Some("7270"))]).await;
    let registry = Arc::new(HealthRegistry::new());
    register_bot_auth_for_tests(&registry, "claude", 7272, None, Vec::new(), false).await;
    register_bot_auth_for_tests(&registry, "codex", 7270, None, Vec::new(), false).await;
    let id = attach(
        &store,
        "pc",
        "persistent",
        choice("claude", Some("claude-test")),
    )
    .await;
    let claimed = store.claim_run_now(&id).await.unwrap().unwrap();
    // No bot can prepare a thread here; a run without the fallback pin starts on the route channel.
    sqlx::query("UPDATE routine_runs SET run_spec = run_spec - 'primary_fallback'")
        .execute(&pool)
        .await
        .unwrap();
    let executor = build_routine_agent_executor(Arc::new(pool.clone()), Some(registry), 60);
    let run = executor.start_agent_run(
        &store,
        claimed,
        "work".into(),
        None,
        None,
        None,
        None,
        false,
    );
    let result = OWNER.scope(handle.clone(), run).await.unwrap();
    assert_eq!(result.status, "running", "{result:?}");
    let run = store
        .list_running_agent_runs(10)
        .await
        .unwrap()
        .pop()
        .unwrap();
    let stored = run.result_json.unwrap();
    let saved = OwnerInput::restore(stored["owner_input"].clone()).unwrap();
    let original = serde_json::from_value(saved.original.clone()).unwrap();
    let context = handle
        .v2_admission_context(original, saved.ticket.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(context["provider"], "claude", "{context}");
    assert_eq!(context["parent_channel_id"], "7272", "{context}");
    assert_eq!(context["metadata"]["model"], "claude-test", "{context}");
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_provider_the_agent_has_no_channel_for_fails_the_run_instead_of_running_elsewhere_pg() {
    let (db, pool, store) = setup(&[("solo", "claude", None, Some("7272"), None)]).await;
    let registry = Arc::new(HealthRegistry::new());
    register_bot_auth_for_tests(&registry, "claude", 7272, None, Vec::new(), false).await;
    let id = attach(&store, "solo", "persistent", ProviderChoice::default()).await;
    // The agent lost its codex channel after the choice was stored.
    sqlx::query("UPDATE routines SET provider = 'codex'")
        .execute(&pool)
        .await
        .unwrap();
    let executor = build_routine_agent_executor(Arc::new(pool.clone()), Some(registry), 60);
    let outcome = start(&executor, &store, &id).await;
    assert_eq!(outcome.status, "failed", "{outcome:?}");
    let error = outcome.error.unwrap_or_default();
    assert!(error.contains("has no codex provider channel"), "{error}");
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_patch_applies_from_the_next_claim_and_an_unset_choice_keeps_the_primary_pg() {
    let pc = ("pc", "claude", None, Some("7270"), Some("7271"));
    let (db, pool, store) =
        setup(&[pc, ("other", "claude", None, Some("7280"), Some("7281"))]).await;
    let executor = build_routine_agent_executor(
        Arc::new(pool.clone()),
        Some(Arc::new(HealthRegistry::new())),
        60,
    );
    let id = attach(&store, "pc", "persistent", ProviderChoice::default()).await;
    let in_flight = store.claim_run_now(&id).await.unwrap().unwrap();
    let patch = RoutinePatch {
        agent_id: Some("other".into()),
        provider_choice: Some(choice("codex", Some("gpt-next"))),
        ..RoutinePatch::default()
    };
    store.patch_routine(&id, patch).await.unwrap().unwrap();
    let run = executor.start_agent_run(
        &store,
        in_flight,
        "work".into(),
        None,
        None,
        None,
        None,
        false,
    );
    let outcome = run.await.unwrap();
    let result = outcome.result_json.unwrap();
    assert_eq!(outcome.status, "deferred", "{result}");
    assert_eq!(result["error"], "provider runtime not registered: claude");
    assert_eq!(result["agent_id"], "pc");
    sqlx::query("UPDATE routine_runs SET status = 'succeeded', finished_at = NOW()")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE routines SET in_flight_run_id = NULL")
        .execute(&pool)
        .await
        .unwrap();
    let outcome = start(&executor, &store, &id).await;
    let result = outcome.result_json.unwrap();
    assert_eq!(
        result["error"], "provider runtime not registered: codex",
        "{result}"
    );
    assert_eq!(result["agent_id"], "other");
    let spec: Value =
        sqlx::query_scalar("SELECT run_spec FROM routine_runs WHERE status = 'running'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        (&spec["provider"], &spec["model"]),
        (&json!("codex"), &json!("gpt-next"))
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_fresh_routine_on_a_provider_without_process_turns_starts_a_channel_session_pg() {
    let (db, pool, store) = setup(&[("ag", "antigravity", Some("7290"), None, None)]).await;
    let registry = Some(Arc::new(HealthRegistry::new()));
    let executor = build_routine_agent_executor(Arc::new(pool.clone()), registry, 60)
        .with_headless_fresh_agents(true);
    let id = attach(&store, "ag", "fresh", ProviderChoice::default()).await;
    let outcome = start(&executor, &store, &id).await;
    let result = outcome.result_json.unwrap();
    // Past the process check: only the unregistered runtime holds it back, as for any provider.
    assert_eq!(outcome.status, "deferred", "{result}");
    assert_eq!(
        result["error"],
        "provider runtime not registered: antigravity"
    );
    pool.close().await;
    db.drop().await;
}
#[tokio::test(flavor = "current_thread")]
async fn a_late_old_run_thread_stays_with_its_claim_after_provider_patch_pg() {
    let (db, pool, store) = setup(&[("pc", "claude", None, Some("7270"), Some("7271"))]).await;
    let id = attach(&store, "pc", "persistent", ProviderChoice::default()).await;
    let claimed = store.claim_run_now(&id).await.unwrap().unwrap();
    store
        .patch_routine(
            &id,
            RoutinePatch {
                provider_choice: Some(choice("codex", None)),
                ..RoutinePatch::default()
            },
        )
        .await
        .unwrap();
    assert!(
        store
            .update_run_discord_thread_id(&claimed.run_id, "7279")
            .await
            .unwrap()
    );
    assert_eq!(
        store
            .get_routine(&id)
            .await
            .unwrap()
            .unwrap()
            .discord_thread_id,
        None
    );
    assert_eq!(
        store
            .routine_as_claimed(&id, &claimed.run_id)
            .await
            .unwrap()
            .unwrap()
            .discord_thread_id
            .as_deref(),
        Some("7279")
    );
    pool.close().await;
    db.drop().await;
}
}

provider_choice_tests! { engine
use crate::services::engine_runtime::health_port::{
    HeadlessDmTurnStart, HeadlessTurnPort, HeadlessTurnReservationView, HeadlessTurnStart,
};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::routines::discord_port::{
    RoutineBotHttpPort, RoutineBotHttpResult, RoutineFailureAdmissionPort,
};
use crate::services::routines::session_control::{RoutineSessionController, RoutineTurnStop};
use crate::services::session_host::HostLiveness;
use crate::services::turn_lifecycle::{ForceKillRow, TurnLifecycleStopResult, TurnLifecycleTarget};
use crate::services::turn_orchestrator::{
    ChannelMailboxRegistry, HeadlessTurnStartError, HeadlessTurnStartOutcome,
};
use futures::future::BoxFuture;
use poise::serenity_prelude::{ChannelId, Http, HttpBuilder, MessageId, UserId};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

struct MailboxRuntime {
    http: Arc<Http>,
    claude: ChannelMailboxRegistry,
    antigravity: ChannelMailboxRegistry,
    reservations: AtomicU64,
}

struct Reservation(u64, String);

impl HeadlessTurnReservationView for Reservation {
    fn turn_id(&self) -> &str {
        &self.1
    }
}

impl HeadlessTurnPort for MailboxRuntime {
    type Reservation = Reservation;

    fn reserve_headless_agent_turn(&self, channel: ChannelId) -> Reservation {
        let message = self.reservations.fetch_add(1, Relaxed) + 1;
        Reservation(message, format!("discord:{channel}:{message}"))
    }

    fn start_reserved_headless_agent_turn_with_owner_channel<'a>(
        &'a self,
        start: HeadlessTurnStart,
        reservation: Reservation,
    ) -> BoxFuture<'a, Result<HeadlessTurnStartOutcome, HeadlessTurnStartError>> {
        Box::pin(async move {
            let registry = match start.owner_provider {
                ProviderKind::Antigravity => &self.antigravity,
                ProviderKind::Claude => &self.claude,
                provider => panic!("unexpected mailbox provider {provider:?}"),
            };
            assert!(
                registry
                    .handle(start.turn_channel_id)
                    .try_start_turn(
                        Arc::new(CancelToken::new()),
                        UserId::new(1),
                        MessageId::new(reservation.0),
                    )
                    .await
            );
            Ok(HeadlessTurnStartOutcome::started(reservation.1, None))
        })
    }

    fn reserve_headless_agent_turn_in_dm<'a>(
        &'a self,
        _: ChannelId,
        _: u64,
        _: &'a ProviderKind,
    ) -> BoxFuture<'a, Result<(ChannelId, Reservation), HeadlessTurnStartError>> {
        panic!("thread routine must not reserve a DM")
    }

    fn start_reserved_headless_agent_turn_in_dm<'a>(
        &'a self,
        _: HeadlessDmTurnStart,
        _: Reservation,
    ) -> BoxFuture<'a, Result<HeadlessTurnStartOutcome, HeadlessTurnStartError>> {
        panic!("thread routine must not start a DM")
    }
}

impl RoutineLaunchRuntime for MailboxRuntime {
    fn provider_registered<'a>(&'a self, _: &'a ProviderKind) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }
}

impl RoutineBotHttpPort for MailboxRuntime {
    fn resolve<'a>(&'a self, _: &'a str) -> BoxFuture<'a, RoutineBotHttpResult> {
        Box::pin(async { Ok(self.http.clone()) })
    }
}

impl RoutineFailureAdmissionPort for MailboxRuntime {
    fn admit<'a>(
        &'a self,
        _: &'a sqlx::PgPool,
        _: &'a ProviderKind,
        _: Option<u64>,
        _: &'a str,
        _: HostLiveness,
    ) -> BoxFuture<'a, bool> {
        panic!("start must not enter completion recovery")
    }
}

impl RoutineTurnStop for MailboxRuntime {
    fn force_kill<'a>(
        &'a self,
        _: &'a TurnLifecycleTarget,
        _: Option<ForceKillRow<'a>>,
        _: &'a str,
        _: &'static str,
    ) -> BoxFuture<'a, TurnLifecycleStopResult> {
        panic!("start must not stop a provider turn")
    }
}

#[tokio::test(flavor = "current_thread")]
async fn routine_thread_mailbox_follows_verified_provider_pg() {
    use axum::{Json, Router, http::StatusCode, routing::get};

    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool, store) = setup(&[("pc", "claude", None, Some("7270"), None)]).await;
    sqlx::query(
        "UPDATE agents SET provider_channels = '{\"antigravity\":\"7271\"}' WHERE id = 'pc'",
    )
    .execute(&pool)
    .await
    .unwrap();

    let writes = Arc::new(AtomicU64::new(0));
    let posts = writes.clone();
    let app = Router::new()
        .route("/api/v10/channels/{thread}", get(|axum::extract::Path(thread): axum::extract::Path<String>| async move {
            Json(json!({"id": thread, "type": 11, "guild_id": "1", "parent_id": "7271",
                "name": "routine", "thread_metadata": {"archived": false, "auto_archive_duration": 1440,
                "archive_timestamp": "2026-12-08T00:00:00Z", "locked": false}}))
        }))
        .fallback(move || async move {
            posts.fetch_add(1, Relaxed);
            StatusCode::BAD_REQUEST
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let runtime = Arc::new(MailboxRuntime {
        http: Arc::new(
            HttpBuilder::new("test-token")
                .proxy(format!("http://{address}"))
                .ratelimiter_disabled(true)
                .build(),
        ),
        claude: ChannelMailboxRegistry::default(),
        antigravity: ChannelMailboxRegistry::default(),
        reservations: AtomicU64::new(0),
    });
    let pool = Arc::new(pool);
    let executor = RoutineAgentExecutor::new(
        pool.clone(),
        Some(runtime.clone()),
        RoutineAgentPorts {
            bot_http: Some(runtime.clone()),
            failure_admission: runtime.clone(),
            owner_input: None,
            process: None,
            session_controller: RoutineSessionController::new(pool.clone(), runtime.clone()),
        },
        60,
    )
    .with_headless_fresh_agents(true);

    for (provider, thread) in [
        (ProviderChoice::default(), 7272),
        (choice("claude", None), 7273),
    ] {
        let thread_text = thread.to_string();
        let id = attach(
            &store,
            "pc",
            if thread == 7272 {
                "fresh"
            } else {
                "persistent"
            },
            provider.clone(),
        )
        .await;
        store
            .patch_routine(
                &id,
                RoutinePatch {
                    discord_thread_id: Some(Some(thread_text.clone())),
                    max_retries: Some(2),
                    ..RoutinePatch::default()
                },
            )
            .await
            .unwrap()
            .unwrap();

        let before = runtime.reservations.load(Relaxed);
        let outcome = start(&executor, &store, &id).await;
        let run = store.list_runs(&id, 1).await.unwrap().pop().unwrap();
        assert_eq!(run.id, outcome.run_id);
        let channel = ChannelId::new(thread);
        assert!(
            runtime.claude.peek(channel).is_none(),
            "Claude mailbox received an Antigravity thread routine: {outcome:?}"
        );
        if provider.provider.is_none() {
            assert_eq!(outcome.status, "running", "{outcome:?}");
            let admitted = runtime.antigravity.peek(channel).unwrap().snapshot().await;
            assert!(admitted.active_user_message_id.is_some());
            let result = run.result_json.unwrap();
            assert_eq!(result["provider"], "antigravity");
            assert_eq!(result["parent_channel_id"], "7271");
            assert_eq!(result["execution_mode"], "tmux");
            assert_eq!(runtime.reservations.load(Relaxed), before + 1);
        } else {
            assert_eq!(run.status, "failed", "{outcome:?}");
            assert!(run.error.unwrap().contains("provider mismatch"));
            assert!(run.turn_id.is_none());
            assert!(runtime.antigravity.peek(channel).is_none());
            assert_eq!(runtime.reservations.load(Relaxed), before);
        }
    }

    assert_eq!(writes.load(Relaxed), 0);
    let notices: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM message_outbox WHERE source = 'retained_input_notice'",
    )
    .fetch_one(&*pool)
    .await
    .unwrap();
    assert_eq!(notices, 0);
    server.abort();
    pool.close().await;
    db.drop().await;
}
}
