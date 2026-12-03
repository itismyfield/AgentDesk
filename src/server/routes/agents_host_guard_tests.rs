//! HTTP diagnostics and provider-auth routes on every stored host case, through their handlers.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};

use super::AppState;
use crate::services::discord::host_defer_gate::tests::{Case, ScriptedTmux, postgres};
use crate::services::discord::host_teardown_gate::test_support::Stored;

fn state(pool: sqlx::PgPool) -> AppState {
    let config = crate::config::Config::default();
    let engine = crate::ke_engine_test_host::policy_engine(&config).expect("policy engine");
    let broadcast_tx = crate::eventbus::new_broadcast();
    let batch_buffer = crate::eventbus::spawn_batch_flusher(broadcast_tx.clone());
    AppState {
        pg_pool: Some(pool),
        engine,
        config: Arc::new(config),
        broadcast_tx,
        batch_buffer,
        health_registry: None,
        cluster_instance_id: None,
    }
}

/// Seeds `case` as a working turn of `agent` on `host`, with a fresh heartbeat.
async fn seed_turn(
    pool: &sqlx::PgPool,
    case: Case,
    (agent, name): (&str, &str),
    host: &str,
    channel: u64,
) -> i64 {
    let key = format!("claude/p4c2/{host}:{name}");
    case.seed(pool, &key, name, channel).await;
    sqlx::query("INSERT INTO agents (id, name, provider) VALUES ($1, $1, 'claude')")
        .bind(agent)
        .execute(pool)
        .await
        .expect("seed agent");
    sqlx::query(
        "UPDATE sessions SET agent_id = $2, thread_channel_id = $3, status = 'turn_active',
                last_heartbeat = NOW(), instance_id = NULL
          WHERE session_key = $1 RETURNING id",
    )
    .bind(&key)
    .bind(agent)
    .bind(channel.to_string())
    .fetch_one(pool)
    .await
    .map(|row| sqlx::Row::get(&row, "id"))
    .expect("working session row")
}

fn naming<'a>(calls: &'a [String], name: &str) -> Vec<&'a String> {
    calls.iter().filter(|call| call.contains(name)).collect()
}

async fn row_status(pool: &sqlx::PgPool, id: i64) -> String {
    let status = sqlx::query_scalar("SELECT status FROM sessions WHERE id = $1").bind(id);
    status.fetch_one(pool).await.expect("session status")
}

// Diag, output, turn status and stop show a non-legacy session, local or remote, as unsupported
// with no tmux probe, capture or stop by its name; a legacy row reads and stops as in main.
#[tokio::test]
async fn diagnostics_routes_never_probe_a_non_legacy_session_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::install();
    let (db, pool) = postgres().await;
    let state = state(pool.clone());
    let provider = crate::services::provider::ProviderKind::Claude;
    let local = crate::services::platform::hostname_short();
    let hosts = [local.as_str(), "p4c2-remote"];
    for (h, host) in hosts.into_iter().enumerate() {
        for (n, case) in Case::ALL.into_iter().enumerate() {
            if !case.has_row() {
                continue;
            }
            let legacy = case == Case::Stored(Stored::Legacy);
            let what = (host, case);
            let (agent, name) = (
                format!("p4c2-agent-{h}-{n}"),
                provider.build_tmux_session_name(&format!("p4c2-diag-{h}-{n}")),
            );
            let channel = 1_479_671_302_387_065_000 + (h * 10 + n) as u64;
            let id = seed_turn(&pool, case, (&agent, &name), host, channel).await;
            tmux.take_calls();

            let diag = super::agent_diag(State(state.clone()), Path(agent.clone())).await;
            let Ok((StatusCode::OK, Json(diag))) = diag else {
                panic!("{what:?}: diag failed");
            };
            let observed = |field: &str| diag[field]["state"].as_str().map(str::to_string);
            let unsupported = Some("host_unsupported".to_string());
            let adoption = observed("tmux_relay_adoption") == unsupported;
            assert_eq!(adoption, !legacy, "{what:?}: {diag}");
            let readiness = observed("tui_prompt_readiness") == unsupported;
            assert_eq!(readiness, !legacy, "{what:?}: {diag}");

            let query =
                Query(crate::services::dispatched_sessions::TmuxOutputQuery { lines: None });
            let output = super::super::dispatched_sessions::tmux_output;
            let (status, Json(output)) =
                output(State(state.clone()), HeaderMap::new(), Path(id), query).await;
            let expected = if legacy {
                StatusCode::OK
            } else {
                StatusCode::CONFLICT
            };
            assert_eq!(status, expected, "{what:?}: {output}");

            let turn = super::agent_turn(State(state.clone()), Path(agent.clone())).await;
            let Ok((StatusCode::OK, Json(turn))) = turn else {
                panic!("{what:?}: turn status failed");
            };
            let turn_unsupported = turn["host_unsupported"].is_string();
            assert_eq!(turn_unsupported, !legacy, "{what:?}: {turn}");

            let calls = tmux.take_calls();
            let named = naming(&calls, &name).is_empty();
            assert_eq!(named, !legacy, "{what:?}: {calls:?}");

            let (status, Json(stop)) =
                super::stop_agent_turn(State(state.clone()), Path(agent.clone())).await;
            let refused = stop["unsupported"].is_string();
            assert_eq!(refused, !legacy, "{what:?}: {status} {stop}");
            if !legacy {
                assert_eq!(status, StatusCode::CONFLICT, "{what:?}: {stop}");
                let row = row_status(&pool, id).await;
                assert_eq!(row, "turn_active", "{what:?}: the row is not marked");
                let calls = tmux.take_calls();
                assert!(naming(&calls, &name).is_empty(), "{what:?}: {calls:?}");

                // A stale heartbeat reads idle, still named unsupported rather than tmux-dead.
                let stale =
                    "UPDATE sessions SET last_heartbeat = NOW() - INTERVAL '1 hour' WHERE id = $1";
                sqlx::query(stale)
                    .bind(id)
                    .execute(&pool)
                    .await
                    .expect("stale");
                let turn = super::agent_turn(State(state.clone()), Path(agent.clone())).await;
                let Ok((StatusCode::OK, Json(turn))) = turn else {
                    panic!("{what:?}: idle turn status failed");
                };
                let idle = (
                    turn["status"].as_str(),
                    turn["host_unsupported"].is_string(),
                );
                assert_eq!(idle, (Some("idle"), true), "{what:?}: {turn}");
                // An idle stop names the host refusal too, not a missing active turn.
                let (status, Json(stop)) =
                    super::stop_agent_turn(State(state.clone()), Path(agent.clone())).await;
                let refused = (status, stop["unsupported"].as_str());
                let expected = (StatusCode::CONFLICT, Some("session_host_not_tmux"));
                assert_eq!(refused, expected, "{what:?}: {stop}");
                let row = row_status(&pool, id).await;
                assert_eq!(row, "turn_active", "{what:?}: the idle row is not marked");
                let calls = tmux.take_calls();
                assert!(naming(&calls, &name).is_empty(), "{what:?}: {calls:?}");
            }
        }
    }
    db.drop().await;
}

// A provider-auth login target another host's marker claims is refused before the profile
// home or org.yaml changes and before any tmux call.
#[tokio::test]
async fn auth_login_routes_refuse_a_target_another_host_claims() {
    use super::super::provider_auth_profiles::{LoginStartBody, login_start, remove_profile};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::install();
    // A regression must not reach the real profile root under the user's home.
    let scratch_home = tempfile::tempdir().expect("scratch home");
    let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
    let _home = set("HOME", scratch_home.path());
    let provider = crate::services::provider::ProviderKind::Claude;
    let profile = "p4c2-herdr-login";
    let session =
        crate::services::provider_auth_profile::login_tmux_session_name(&provider, profile);
    let marker = crate::services::tmux_common::session_temp_path(&session, "host_kind");
    std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(&marker, "herdr").unwrap();
    let home = crate::services::provider_auth_profile::extra_account_home(&provider, profile);

    let body = Some(Json(LoginStartBody {
        profile_id: Some(profile.to_string()),
    }));
    let started = login_start(Path("claude".to_string()), body).await;
    let error = started.expect_err("the login start is refused");
    assert_eq!(error.status(), StatusCode::CONFLICT, "{error:?}");
    assert!(
        !home.expect("profile home").exists(),
        "no profile home is created"
    );

    let removed = remove_profile(Path(("claude".to_string(), profile.to_string()))).await;
    let error = removed.expect_err("the unlink is refused");
    assert_eq!(error.status(), StatusCode::CONFLICT, "{error:?}");
    assert_eq!(tmux.take_calls(), Vec::<String>::new(), "no tmux call");

    std::fs::remove_file(&marker).unwrap();
    let removed = remove_profile(Path(("claude".to_string(), profile.to_string()))).await;
    let error = removed.expect_err("main's unlink finds no such profile");
    assert_ne!(error.status(), StatusCode::CONFLICT, "{error:?}");
}

// A dispatch cancel and an agent stop of a runtime turn on another host answer a conflict and
// change no turn, session row or dispatch; a legacy turn's stop marks its row as in main.
#[tokio::test]
async fn stop_routes_keep_a_runtime_turn_on_another_host_pg() {
    use crate::services::discord::host_teardown_fixture_test_host::runtime;
    use crate::services::discord::host_teardown_gate::test_support::nameless_turn;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _tmux = ScriptedTmux::install();
    let (db, pool) = postgres().await;
    let (shared, registry) = runtime(&pool).await;
    let mut state = state(pool.clone());
    state.health_registry = Some(registry.clone());
    let provider = crate::services::provider::ProviderKind::Claude;
    // A remote row reads working by its heartbeat, so no tmux probe decides the route.
    let remote = "p6asb-remote";
    for (n, other_host) in [true, false].into_iter().enumerate() {
        let (agent, name) = (
            format!("p6asb-agent-{n}"),
            provider.build_tmux_session_name(&format!("p6asb-stop-{n}")),
        );
        let channel = 1_479_671_302_387_066_000 + n as u64;
        let legacy = Case::Stored(Stored::Legacy);
        let id = seed_turn(&pool, legacy, (&agent, &name), remote, channel).await;
        let dispatch = format!("p6asb-dispatch-{n}");
        sqlx::query("INSERT INTO task_dispatches (id, title, dispatch_type, status) VALUES ($1, 'p6asb', 'implementation', 'dispatched')")
            .bind(&dispatch)
            .execute(&pool)
            .await
            .expect("seed dispatch");
        sqlx::query(
            "UPDATE sessions SET provider = 'claude', active_dispatch_id = $2 WHERE id = $1",
        )
        .bind(id)
        .bind(&dispatch)
        .execute(&pool)
        .await
        .expect("bind the dispatch");
        let channel_id = poise::serenity_prelude::ChannelId::new(channel);
        let token = nameless_turn(&shared, channel_id).await;
        if other_host {
            // The runtime's turn moved to a session whose marker names another host.
            let moved = format!("{name}-moved");
            let marker = crate::services::tmux_common::session_temp_path(&moved, "host_kind");
            std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
            std::fs::write(&marker, "herdr").unwrap();
            token.bind_claude_tmux_session(&moved);
        }

        let (status, Json(stop)) =
            super::stop_agent_turn(State(state.clone()), Path(agent.clone())).await;
        let what = format!("other_host={other_host}");
        let cancelled = || token.cancelled.load(std::sync::atomic::Ordering::SeqCst);
        if other_host {
            assert_eq!(status, StatusCode::CONFLICT, "{what}: {stop}");
            assert_eq!(
                stop["unsupported"], "session_host_not_tmux",
                "{what}: {stop}"
            );
            assert_eq!(row_status(&pool, id).await, "turn_active", "{what}");
            assert!(!cancelled(), "{what}: the turn runs on");
        } else {
            assert_eq!(status, StatusCode::OK, "{what}: {stop}");
            assert_eq!(row_status(&pool, id).await, "disconnected", "{what}");
            assert!(cancelled(), "{what}");
        }

        let service = crate::services::queue::QueueService::new(Some(pool.clone()));
        let cancel = service.cancel_dispatch(Some(&registry), &dispatch).await;
        let dispatch_status: String =
            sqlx::query_scalar("SELECT status FROM task_dispatches WHERE id = $1")
                .bind(&dispatch)
                .fetch_one(&pool)
                .await
                .expect("dispatch status");
        if other_host {
            let error = cancel.expect_err("the dispatch cancel is refused");
            assert_eq!(error.status(), StatusCode::CONFLICT, "{what}: {error:?}");
            assert_eq!(dispatch_status, "dispatched", "{what}");
            assert_eq!(row_status(&pool, id).await, "turn_active", "{what}");
            assert!(!cancelled(), "{what}: the turn runs on");
        } else {
            assert!(cancel.is_ok(), "{what}: {cancel:?}");
            assert_eq!(dispatch_status, "cancelled", "{what}");
        }
    }
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn command_unattributed_legacy_stop_and_dispatch_keep_off_fallback_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::install();
    let (db, pool) = postgres().await;

    for dispatch_case in [false, true] {
        let label = format!("unattributed-{dispatch_case}");
        let provider = crate::services::provider::ProviderKind::Claude;
        let name = provider.build_tmux_session_name(&label);
        let id = seed_turn(
            &pool,
            Case::Stored(Stored::Legacy),
            (&label, &name),
            "remote-home",
            9200000000000201 + u64::from(dispatch_case),
        )
        .await;
        sqlx::query("UPDATE sessions SET thread_channel_id=NULL WHERE id=$1")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO task_dispatches (id,title,dispatch_type,status) VALUES ($1,'unattributed','implementation','dispatched')").bind(&label).execute(&pool).await.unwrap();
        sqlx::query("UPDATE sessions SET active_dispatch_id=$2 WHERE id=$1")
            .bind(id)
            .bind(&label)
            .execute(&pool)
            .await
            .unwrap();
        tmux.take_calls();
        if dispatch_case {
            let result = crate::services::queue::QueueService::new(Some(pool.clone()))
                .cancel_dispatch(
                    None::<&std::sync::Arc<crate::services::discord::health::HealthRegistry>>,
                    &label,
                )
                .await;
            assert!(result.unwrap()["ok"].as_bool().unwrap());
        } else {
            let (status, Json(body)) =
                super::stop_agent_turn(State(state(pool.clone())), Path(label.clone())).await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        assert_eq!(row_status(&pool, id).await, "disconnected");
        let status: String = sqlx::query_scalar("SELECT status FROM task_dispatches WHERE id=$1")
            .bind(&label)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            status,
            if dispatch_case {
                "cancelled"
            } else {
                "dispatched"
            }
        );
        let calls = tmux.take_calls();
        assert!(
            calls.iter().any(|call| call.contains(&name)),
            "Legacy tmux-name fallback: {calls:?}"
        );
    }

    pool.close().await;
    db.drop().await;
}

/// A synthetic Discord thread id; no real channel carries it.
const THREAD_ID: &str = "1489000000000000001";

/// A thread session is listed under its parent channel's agent, also when the thread name
/// truncates the parent name or the thread row was stored with no agent.
#[tokio::test(flavor = "current_thread")]
async fn thread_session_hook_lists_under_parent_session_agent_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _tmux = ScriptedTmux::install();
    let (pg_db, pool) = postgres().await;
    let agent = "thread-parent-agent";
    // Synthetic parent channel ids the agent binds; no real channel carries them.
    let (long_parent, korean_parent) = ("1489000000000000002", "1489000000000000003");
    crate::db::agents::insert_agent_channels_for_tests(
        &pool,
        agent,
        Some(long_parent),
        Some(korean_parent),
    )
    .await;
    let host = crate::services::platform::hostname_short();
    let claude = crate::services::provider::ProviderKind::Claude;
    // (parent channel name, parent channel id sent by the runtime, thread id, seed agentless thread row)
    let cases = [
        ("adk-cc", None, THREAD_ID, false),
        (
            "abcdefghijklmnopqrstuvwxyz-cc",
            Some(long_parent),
            "1489000000000000011",
            true,
        ),
        (
            "에이전트데스크-작업채널",
            Some(korean_parent),
            "1489000000000000021",
            false,
        ),
    ];
    let mut thread_keys = Vec::new();
    for (parent_name, parent_channel, thread_id, seed_agentless_thread) in cases {
        let parent_key = format!("{host}:{}", claude.build_tmux_session_name(parent_name));
        let thread_name = claude.build_tmux_session_name(&format!("{parent_name}-t{thread_id}"));
        let thread_key = format!("{host}:{thread_name}");
        let insert =
            "INSERT INTO sessions (session_key, agent_id, provider, status, last_heartbeat)
                      VALUES ($1, $2, 'claude', 'idle', NOW())";
        let parent = sqlx::query(insert).bind(&parent_key).bind(agent);
        parent.execute(&pool).await.unwrap();
        // The agent FK admits no empty string, so an unattributed thread row holds NULL.
        if seed_agentless_thread {
            let thread = sqlx::query(insert).bind(&thread_key).bind(None::<&str>);
            thread.execute(&pool).await.unwrap();
        }

        // The runtime reports a thread turn with the thread's own channel id, which no agent binds.
        let body = serde_json::json!({"session_key": thread_key, "provider": "claude",
            "status": "turn_active", "channel_id": thread_id,
            "parent_channel_id": parent_channel});
        let answer = super::super::dispatched_sessions::hook_session(
            State(state(pool.clone())),
            Query(Default::default()),
            Json(serde_json::from_value(body).unwrap()),
        );
        assert_eq!(answer.await.unwrap().0, StatusCode::OK, "{thread_key}");
        thread_keys.push(thread_key);
    }

    let listed =
        crate::services::agents::query::load_agent_dispatched_sessions_pg_json(&pool, agent, None)
            .await
            .unwrap_or_else(|_| panic!("list dispatched sessions for {agent}"));
    let keys: Vec<&str> = listed
        .iter()
        .filter_map(|session| session["session_key"].as_str())
        .collect();
    for thread_key in &thread_keys {
        assert!(
            keys.contains(&thread_key.as_str()),
            "{thread_key}: {keys:?}"
        );
    }
    pool.close().await;
    pg_db.drop().await;
}

/// Refuses every row so the read stays on heartbeats and never probes or captures tmux.
fn refuse_host<'a>(
    _: &'a sqlx::PgPool,
    _: Option<&'a str>,
    _: Option<&'a str>,
    _: &'a str,
    _: &'a str,
) -> futures::future::BoxFuture<'a, Option<String>> {
    Box::pin(async { Some("test host".to_string()) })
}

async fn seed_session(
    pool: &sqlx::PgPool,
    key: &str,
    status: &str,
    thread: Option<&str>,
    age_secs: i64,
) {
    sqlx::query(
        "INSERT INTO sessions (session_key, agent_id, provider, status, thread_channel_id,
                               last_heartbeat, created_at)
         VALUES ($1, 'turn-agent', 'claude', $2, $3,
                 NOW() - make_interval(secs => $4), NOW() - INTERVAL '1 hour')",
    )
    .bind(key)
    .bind(status)
    .bind(thread)
    .bind(age_secs as f64)
    .execute(pool)
    .await
    .unwrap();
}

async fn turn_status(seed: &[(&str, &str, Option<&str>, i64)]) -> serde_json::Value {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (pg_db, pool) = postgres().await;
    crate::db::agents::insert_agent_channels_for_tests(&pool, "turn-agent", Some("7884891"), None)
        .await;
    for (key, status, thread, age) in seed {
        seed_session(&pool, key, status, *thread, *age).await;
    }
    let status =
        crate::services::agents::turn::load_agent_turn_status_pg(&pool, "turn-agent", refuse_host)
            .await
            .unwrap_or_else(|_| panic!("turn status"));
    pool.close().await;
    pg_db.drop().await;
    status
}

const MAIN: &str = "remote-i8489:AgentDesk-claude-adk-cc";
const THREAD: &str = "remote-i8489:AgentDesk-claude-adk-cc-t1489000000000000001";

/// The turn status lists every working session, so concurrent channel and thread turns all show.
#[tokio::test(flavor = "current_thread")]
async fn concurrent_channel_and_thread_turns_both_listed_pg() {
    let status = turn_status(&[
        (MAIN, "turn_active", None, 5),
        (THREAD, "turn_active", Some(THREAD_ID), 10),
        ("remote-i8489:AgentDesk-claude-adk-old", "idle", None, 20),
    ])
    .await;
    let listed: Vec<(&str, &str)> = status["active_sessions"]
        .as_array()
        .unwrap_or_else(|| panic!("active_sessions missing: {status}"))
        .iter()
        .map(|session| {
            let field = |name: &str| session[name].as_str().unwrap_or("-");
            (field("session_key"), field("thread_channel_id"))
        })
        .collect();
    assert_eq!(listed, [(MAIN, "-"), (THREAD, THREAD_ID)], "{status}");
}

/// The turn status keeps its single-session top-level fields.
#[tokio::test(flavor = "current_thread")]
async fn turn_status_top_level_fields_unchanged_pg() {
    let idle = turn_status(&[]).await;
    let mut expected_idle = serde_json::json!({"agent_id": "turn-agent", "status": "idle",
        "recent_output_source": "none", "tool_events": [], "tool_count": 0});
    for field in [
        "started_at",
        "updated_at",
        "recent_output",
        "session_key",
        "tmux_session",
        "provider",
        "thread_channel_id",
        "active_dispatch_id",
        "last_heartbeat",
        "current_tool_line",
        "prev_tool_status",
    ] {
        expected_idle[field] = serde_json::Value::Null;
    }
    for (field, value) in expected_idle.as_object().unwrap() {
        assert_eq!(&idle[field], value, "{field}: {idle}");
    }

    let working = turn_status(&[
        (THREAD, "turn_active", Some(THREAD_ID), 5),
        (MAIN, "idle", None, 10),
    ])
    .await;
    let expected = serde_json::json!({
        "agent_id": "turn-agent",
        "status": "turn_active",
        "session_key": THREAD,
        "tmux_session": "AgentDesk-claude-adk-cc-t1489000000000000001",
        "provider": "claude",
        "thread_channel_id": THREAD_ID,
        "active_dispatch_id": null,
        "recent_output": null,
        "recent_output_source": "none",
        "tool_events": [],
        "tool_count": 0,
        "host_unsupported": "test host",
    });
    for (field, value) in expected.as_object().unwrap() {
        assert_eq!(&working[field], value, "{field}: {working}");
    }
    for field in ["started_at", "last_heartbeat"] {
        assert!(working[field].is_string(), "{field}: {working}");
    }
}
