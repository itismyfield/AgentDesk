use crate::services::session_host;
use std::{future::Future, sync::Arc, time::Duration};

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};

use crate::db::test_postgres_db::TestPostgresDb;
use crate::server::routes::api_transport_tests::pg_route_state;
use crate::services::chat::host_teardown_fixture_test_host as host_runtime;
use crate::services::chat::host_teardown_gate::test_support as host;

const WITNESS_DEADLINE: Duration = Duration::from_secs(10);

async fn witness_step<T>(label: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(WITNESS_DEADLINE, future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {label}"))
}

#[tokio::test(flavor = "current_thread")]
async fn retired_provider_session_row_lists_and_reads_as_unsupported_pg() {
    use crate::domain::provider::ProviderKind;
    use crate::services::provider::session_source::session_provider;
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate_with_max_connections(4).await;
    let host = crate::services::platform::hostname_short();
    for id in ["gemini", "grok", "opencode", "qwen"] {
        let tmux = format!("AgentDesk-{id}-dev");
        let key = format!("{id}/hash123/{host}:{tmux}");
        sqlx::query(
            "INSERT INTO sessions (channel_id, session_key, provider, status, last_heartbeat)
             VALUES ($1, $2, $1, 'idle', NOW())",
        )
        .bind(id)
        .bind(&key)
        .execute(&pool)
        .await
        .unwrap();
        for stored in [Some(id), None] {
            assert_eq!(
                session_provider(stored, Some(&key), &tmux),
                Some(ProviderKind::Unsupported(id.to_string())),
                "stored={stored:?}"
            );
        }
    }
    let rows = crate::services::dispatched_sessions::list_dispatched_sessions_pg(&pool, true)
        .await
        .unwrap();
    let mut listed: Vec<_> = rows
        .iter()
        .filter_map(|row| row["provider"].as_str())
        .collect();
    listed.sort_unstable();
    assert_eq!(listed, ["gemini", "grok", "opencode", "qwen"]);
    pool.close().await;
    pg_db.drop().await;
}

#[test]
fn hosted_idle_six_hour_scan_rechecks_occupancy_before_disconnect_pg() {
    check_hosted_idle_scan(
        concat!(
            module_path!(),
            "::hosted_idle_six_hour_scan_rechecks_occupancy_before_disconnect_pg"
        ),
        IdleScanCase::Occupied,
    );
}

#[test]
fn hosted_idle_six_hour_scan_retires_a_channel_without_a_runtime_pg() {
    check_hosted_idle_scan(
        concat!(
            module_path!(),
            "::hosted_idle_six_hour_scan_retires_a_channel_without_a_runtime_pg"
        ),
        IdleScanCase::Unowned,
    );
}

#[test]
fn hosted_idle_six_hour_scan_retires_an_ended_pane_without_another_close_pg() {
    check_hosted_idle_scan(
        concat!(
            module_path!(),
            "::hosted_idle_six_hour_scan_retires_an_ended_pane_without_another_close_pg"
        ),
        IdleScanCase::Ended,
    );
}

fn idle_bound_execution(
    rig: &session_host::session_fixture_tests::SessionFixture,
    owner: &crate::db::dispatched_sessions::hosted_execution::HostedOwner,
    nonce: &str,
) -> crate::db::dispatched_sessions::hosted_execution::HostedExecution {
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    use session_host::session_fixture_tests::{KEY, NODE, PANE, SESSION};

    let mut execution = test_support::record(owner, nonce, HostedState::Bound);
    let mut pane = test_support::location(PANE);
    pane.host = "herdr_core".into();
    pane.execution_node = NODE.into();
    pane.endpoint_config_key = KEY.into();
    pane.socket_addr = rig.socket().display().to_string();
    pane.named_session = SESSION.into();
    execution.location = Some(pane);
    let mut expected = rig.expected(nonce);
    expected.binding_provider = owner.provider.clone();
    execution.expected = Some(expected);
    execution
}

#[test]
fn hosted_idle_scan_retires_routine_threads_after_one_hour_pg() {
    check_hosted_idle_scan(
        concat!(
            module_path!(),
            "::hosted_idle_scan_retires_routine_threads_after_one_hour_pg"
        ),
        IdleScanCase::RoutineThread,
    );
}

#[test]
fn hosted_idle_scan_retires_an_ordinary_thread_and_keeps_its_conversation_pg() {
    check_hosted_idle_scan(
        concat!(
            module_path!(),
            "::hosted_idle_scan_retires_an_ordinary_thread_and_keeps_its_conversation_pg"
        ),
        IdleScanCase::OrdinaryThread,
    );
}

#[test]
fn hosted_idle_scan_retires_a_session_with_background_rows_left_open_pg() {
    check_hosted_idle_scan(
        concat!(
            module_path!(),
            "::hosted_idle_scan_retires_a_session_with_background_rows_left_open_pg"
        ),
        IdleScanCase::LeftOpenBackgroundRow,
    );
}

#[test]
fn hosted_idle_scan_keeps_a_session_with_a_schedule_pg() {
    check_hosted_idle_scan(
        concat!(
            module_path!(),
            "::hosted_idle_scan_keeps_a_session_with_a_schedule_pg"
        ),
        IdleScanCase::Scheduled,
    );
}

#[test]
fn native_idle_tick_skips_unsupported_before_budget_pg() {
    check_hosted_idle_scan(
        concat!(
            module_path!(),
            "::native_idle_tick_skips_unsupported_before_budget_pg"
        ),
        IdleScanCase::Budget,
    );
}

#[test]
fn rex_idle_claude_routine_pg() {
    check_idle_scan(
        concat!(module_path!(), "::rex_idle_claude_routine_pg"),
        IdleScanCase::RoutineThread,
        Some(session_host::HostKind::Rex),
    );
}

#[test]
fn hc_idle_codex_routine_waits_for_command_pg() {
    check_idle_scan(
        concat!(
            module_path!(),
            "::hc_idle_codex_routine_waits_for_command_pg"
        ),
        IdleScanCase::CodexRoutine,
        Some(session_host::HostKind::HerdrCore),
    );
}

#[test]
fn rex_idle_codex_pg() {
    check_idle_scan(
        concat!(module_path!(), "::rex_idle_codex_pg"),
        IdleScanCase::Codex,
        Some(session_host::HostKind::Rex),
    );
}

#[test]
fn rex_idle_pending_input_pg() {
    check_idle_scan(
        concat!(module_path!(), "::rex_idle_pending_input_pg"),
        IdleScanCase::PendingInput,
        Some(session_host::HostKind::Rex),
    );
}

#[test]
fn rex_idle_external_claude_pg() {
    check_idle_scan(
        concat!(module_path!(), "::rex_idle_external_claude_pg"),
        IdleScanCase::External,
        Some(session_host::HostKind::Rex),
    );
}

#[test]
fn rex_idle_alongside_hosted_agy_pg() {
    check_idle_scan(
        concat!(module_path!(), "::rex_idle_alongside_hosted_agy_pg"),
        IdleScanCase::WithAgy,
        Some(session_host::HostKind::Rex),
    );
}

#[test]
fn rex_idle_ordinary_thread_pg() {
    check_idle_scan(
        concat!(module_path!(), "::rex_idle_ordinary_thread_pg"),
        IdleScanCase::OrdinaryThread,
        Some(session_host::HostKind::Rex),
    );
}

#[test]
fn hc_idle_ordinary_thread_pg() {
    check_idle_scan(
        concat!(module_path!(), "::hc_idle_ordinary_thread_pg"),
        IdleScanCase::OrdinaryThread,
        Some(session_host::HostKind::HerdrCore),
    );
}

#[test]
fn rex_idle_ended_pg() {
    check_idle_scan(
        concat!(module_path!(), "::rex_idle_ended_pg"),
        IdleScanCase::Ended,
        Some(session_host::HostKind::Rex),
    );
}

#[test]
fn rex_idle_refused_destroy_pg() {
    check_idle_scan(
        concat!(module_path!(), "::rex_idle_refused_destroy_pg"),
        IdleScanCase::RefusedDestroy,
        Some(session_host::HostKind::Rex),
    );
}

#[test]
fn rex_idle_reappeared_pg() {
    check_idle_scan(
        concat!(module_path!(), "::rex_idle_reappeared_pg"),
        IdleScanCase::Reappeared,
        Some(session_host::HostKind::Rex),
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IdleScanCase {
    Codex,
    CodexRoutine,
    PendingInput,
    External,
    WithAgy,
    Occupied,
    Unowned,
    Ended,
    RefusedDestroy,
    Reappeared,
    RoutineThread,
    OrdinaryThread,
    LeftOpenBackgroundRow,
    Budget,
    RepeatedRefusal,
    Scheduled,
}

pub(crate) fn scan_repeated_idle_refusal(name: &str) {
    check_hosted_idle_scan(name, IdleScanCase::RepeatedRefusal);
}

fn check_hosted_idle_scan(name: &str, case: IdleScanCase) {
    check_idle_scan(name, case, None);
}

fn check_idle_scan(name: &str, case: IdleScanCase, kind: Option<session_host::HostKind>) {
    use crate::db::dispatched_sessions::hosted_execution::test_support::{
        externally_owned, owner, wire,
    };
    use crate::domain::provider::ProviderKind;
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::chat::krx_session_host_test_host::hosted_termination_rig;
    use crate::services::session_host::session_fixture_tests::{NODE, SessionFixture};
    use crate::services::tui_prompt_dedupe::{
        self, TuiRuntimeBinding, binding_context, binding_events,
    };
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use serde_json::{Value, json};
    use session_host::registry::session_core_rig_tests::FakeCore;
    use tower::ServiceExt;

    let routine = matches!(
        case,
        IdleScanCase::RoutineThread | IdleScanCase::CodexRoutine
    );
    let thread = routine || case == IdleScanCase::OrdinaryThread;
    let codex = matches!(case, IdleScanCase::Codex | IdleScanCase::CodexRoutine);
    let provider = if codex { "codex" } else { "claude" };
    let (channel_id, logical) = if codex && thread {
        (
            1_234_567_891_234_567,
            "AgentDesk-codex-idle8128-t1234567891234567",
        )
    } else if codex {
        (812807, "AgentDesk-codex-idle8128")
    } else if thread {
        (
            1_234_567_891_234_567,
            "AgentDesk-claude-idle8128-t1234567891234567",
        )
    } else {
        (812806, "AgentDesk-claude-idle8128")
    };
    const NONCE: &str = "81280600000000000000000000000001";
    const SID: &str = "81280600-0000-0000-0000-000000000001";
    if !hosted_termination_rig::in_child(name, channel_id) {
        return;
    }
    let root = crate::config::runtime_root().unwrap();
    let rig = Arc::new(SessionFixture::start());
    let events = root.join("binding-log");
    std::fs::create_dir_all(&events).unwrap();
    let install = rig.thread_installer();
    let prepare = move || {
        install();
        binding_events::set_test_root(Some(&events));
        std::mem::forget(crate::config::session_hosts::force_for_test(
            Some(NODE),
            &[],
        ));
    };
    prepare();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(prepare)
        .build()
        .unwrap()
        .block_on(async {
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate_with_max_connections(4).await;
            let shared = host_runtime::shared_on(&pool).await;
            let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
            if codex {
                shared.settings.write().await.provider = ProviderKind::Codex;
            }
            registry.register(provider.into(), shared.clone()).await;
            host::allow_channels(&shared, &[channel_id]).await;
            let mut state = pg_route_state(pool.clone(), None);
            state.health_registry = Some(registry.clone());
            let config = Arc::make_mut(&mut state.config);
            config.runtime.session_terminate_enabled = Some(true);
            if routine {
                config.session_idle.close_minutes = 90;
            }

            crate::config_live_reload::install(config.clone());
            let mut owner = owner(&channel_id.to_string());
            owner.provider = provider.into();
            owner.logical_key = logical.into();
            owner.owner_node = NODE.into();
            owner.runtime_root = root.display().to_string();
            owner.discord_token_hash = if case == IdleScanCase::Unowned {
                "idle-fixture-former-bot".into()
            } else {
                shared.token_hash.clone()
            };
            let mut execution = idle_bound_execution(&rig, &owner, NONCE);
            let core = FakeCore::start(kind.unwrap_or(session_host::HostKind::HerdrCore));
            let beside = matches!(case, IdleScanCase::OrdinaryThread | IdleScanCase::Ended);
            let _hosts = core.take_over(&mut execution, &[]);
            core.world().beside = beside;
            let key = format!("{provider}/{}/{NODE}:{logical}", owner.discord_token_hash);
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO sessions (session_key, provider, identity_kind, discord_token_hash, channel_id,
                                     instance_id, hosted_execution, status, last_heartbeat, claude_session_id)
                 VALUES ($1, $7, 'discord_channel', $2, $3, $4, $5, 'idle', NOW() - INTERVAL '7 hours', $6)
                 RETURNING id",
            )
            .bind(&key)
            .bind(&owner.discord_token_hash)
            .bind(&owner.channel_id)
            .bind(NODE)
            .bind(wire(&execution))
            .bind(SID).bind(provider)
            .fetch_one(&pool).await.unwrap();
            sqlx::query("UPDATE sessions SET raw_provider_session_id = $2 WHERE id = $1")
                .bind(id).bind(SID).execute(&pool).await.unwrap();
            if case == IdleScanCase::Budget {
                sqlx::query(
                    "INSERT INTO sessions (session_key, provider, identity_kind, discord_token_hash,
                                           channel_id, instance_id, hosted_execution, status, last_heartbeat)
                     SELECT $1 || ':unsupported-' || n, 'claude', 'discord_channel', $2,
                            (812900 + n)::text, $1, '{\"schema\":99,\"state\":\"bound\"}'::jsonb,
                            'idle', NOW() - INTERVAL '9 hours' FROM generate_series(1, 65) n",
                )
                .bind(NODE).bind(&owner.discord_token_hash).execute(&pool).await.unwrap();
            }
            let app = axum::Router::new().nest(
                "/api",
                crate::server::routes::compose_api_router(state.clone()).with_state(state.clone()),
            );
            let supported = || {
                let app = app.clone();
                let key = key.clone();
                async move {
                    let request = Request::post("/api/sessions/idle-cleanup-candidates")
                        .header("content-type", "application/json")
                        .body(Body::from(json!({"keys":[key]}).to_string())).unwrap();
                    let response = app.oneshot(request).await.unwrap();
                    assert_eq!(response.status(), StatusCode::OK);
                    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
                    let page: Value = serde_json::from_slice(&bytes).unwrap();
                    page["decisions"][&key]["supported"].as_bool().unwrap()
                }
            };
            let manual_cleanup = || {
                let app = app.clone();
                let key = key.replace('/', "%2F").replace(':', "%3A");
                async move {
                    let request = Request::post(format!("/api/sessions/{key}/idle-cleanup"))
                        .header("content-type", "application/json")
                        .body(Body::from("{}")).unwrap();
                    let response = app.oneshot(request).await.unwrap();
                    assert_eq!(response.status(), StatusCode::OK);
                    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
                    serde_json::from_slice::<Value>(&bytes).unwrap()
                }
            };
            let marker = session_host::session_temp_path(logical, "host_kind");
            for invalid in ["unknown", "tmux"] {
                std::fs::write(&marker, invalid).unwrap();
                assert!(!supported().await);
            }
            std::fs::write(&marker, &execution.location.as_ref().unwrap().host).unwrap();
            if thread {
                sqlx::query("INSERT INTO agents (id, name) VALUES ('routine-owner', 'routine-owner')")
                    .execute(&pool).await.unwrap();
                sqlx::query("UPDATE sessions SET agent_id = 'routine-owner', thread_channel_id = channel_id WHERE id = $1")
                    .bind(id).execute(&pool).await.unwrap();
            }
            if case == IdleScanCase::LeftOpenBackgroundRow {
                sqlx::query("UPDATE sessions SET active_children = 1 WHERE id = $1")
                    .bind(id).execute(&pool).await.unwrap();
                sqlx::query("INSERT INTO sessions (session_key, provider, status, parent_session_id, spawned_at) VALUES ($1, 'claude', 'turn_active', $2, NOW() - INTERVAL '20 days')")
                    .bind(format!("{key}:child:lost")).bind(id).execute(&pool).await.unwrap();
            }
            if routine {
                sqlx::query("UPDATE sessions SET last_heartbeat = NOW() - INTERVAL '75 minutes' WHERE id = $1")
                    .bind(id).execute(&pool).await.unwrap();
                assert!(!supported().await);
                sqlx::query("INSERT INTO routines (id, agent_id, script_ref, name) VALUES ('fixture', 'routine-owner', 'script', 'test')")
                    .execute(&pool).await.unwrap();
                sqlx::query("INSERT INTO routine_runs (id, routine_id, status, action, result_json) VALUES ('run', 'fixture', 'succeeded', 'agent', $1)")
                    .bind(json!({"reason":"input_enqueued", "provider":provider, "agent_id":"other-agent", "input_thread_id":channel_id.to_string()}))
                    .execute(&pool).await.unwrap();
                assert!(!supported().await);
                sqlx::query("UPDATE routine_runs SET result_json = $1, turn_id = $2 WHERE id = 'run'")
                    .bind(json!({"reason":"input_enqueued", "provider":provider, "agent_id":"routine-owner", "input_thread_id":channel_id.to_string()}))
                    .bind(crate::db::turns::discord_turn_id(channel_id, 81))
                    .execute(&pool).await.unwrap();
            }
            assert!(supported().await);
            let idle_minutes = match case {
                IdleScanCase::RoutineThread | IdleScanCase::CodexRoutine => 60,
                IdleScanCase::Occupied | IdleScanCase::Unowned | IdleScanCase::Ended => {
                    let mut updated = (*state.config).clone();
                    updated.session_idle.close_minutes = 360;
                    crate::config_live_reload::install(updated);
                    360
                }
                _ => 30,
            };
            for (status, minutes) in [("turn_active", 420), ("idle", idle_minutes - 1), ("idle", idle_minutes), ("idle", idle_minutes + 1)] {
                sqlx::query("UPDATE sessions SET status = $2, last_heartbeat = NOW() - $3 * INTERVAL '1 minute' WHERE id = $1")
                    .bind(id).bind(status).bind(f64::from(minutes)).execute(&pool).await.unwrap();
                assert_eq!(supported().await, status == "idle" && minutes >= idle_minutes);
            }
            sqlx::query("UPDATE sessions SET status = 'turn_active' WHERE id = $1")
                .bind(id).execute(&pool).await.unwrap();
            let refused = manual_cleanup().await;
            assert_eq!(refused["preserved_reason"], "session_occupied_or_recent");
            assert_eq!(refused["session_row_disconnected"], Value::Null);
            sqlx::query("UPDATE sessions SET status = 'idle' WHERE id = $1")
                .bind(id).execute(&pool).await.unwrap();
            let launch = binding_context::BindingContext{
                schema:1,provider:provider.into(),execution_nonce:NONCE.into(),
                tmux_session:logical.into(),channel_id:Some(channel_id),owner_runtime_root:owner.runtime_root.clone(),
                host:Some(execution.location.as_ref().unwrap().host.clone()),
                expected_native_session_id:Some(SID.into()),launch_mode:"fresh".into(),first_prompt_digest:None,source_policy:None,resume_start:None,
                created_at:chrono::Utc::now()-chrono::Duration::hours(8),provider_root:Some(root.join("projects")),
            };
            let projects = root.join("projects");
            binding_context::PreparedIncarnation::create(launch).unwrap();
            std::fs::write(session_host::session_temp_path(logical, "spawn_nonce"), NONCE).unwrap();
            std::fs::write(session_host::session_temp_path(logical, "generation"), "1").unwrap();
            crate::services::claude::hosted_turn::hold(NONCE).unwrap();
            let path = if codex {
                projects.join("2026/01/01").join(format!("rollout-{SID}.jsonl"))
            } else {
                projects.join("project").join(format!("{SID}.jsonl"))
            };
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let age = if routine { 0 } else { idle_minutes + 1 };
            let at = chrono::Utc::now() - chrono::Duration::minutes(i64::from(age));
            let user = json!({"type":"user","uuid":"idle-user","sessionId":SID,"timestamp":at,"message":{"role":"user","content":"done"}});
            let end = json!({"type":"system","subtype":"turn_duration","sessionId":SID,"timestamp":at});
            let runtime_kind = if codex {
                std::fs::write(&path,format!("{}\n",json!({"timestamp":at,"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","root_turn_id":"t1"}}))).unwrap();
                RuntimeHandoffKind::CodexTui
            } else {
                std::fs::write(&path, format!("{user}\n{end}\n")).unwrap();
                RuntimeHandoffKind::ClaudeTui
            };
            tui_prompt_dedupe::register_tmux_runtime_binding(logical, TuiRuntimeBinding {
                runtime_kind,
                output_path: path.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some(SID.into()),
                last_offset: 0,
                relay_last_offset: None,
            });
            if !codex { crate::services::claude_tui::activity::bind_source_for_tests(logical); }
            let closes = || core.world().calls.iter().filter(|m| *m == "terminal.kill").count();
            let mut scan = crate::services::dispatched_sessions::IdleCleanupScan::default();
            let ctx = (&state).into();
            let channel = crate::domain::ids::ChannelId::new(channel_id);
            let read_row = || {
                sqlx::query_as::<_, (String, String, String)>(
                    "SELECT status, hosted_execution->>'state', claude_session_id FROM sessions WHERE id = $1",
                )
                .bind(id)
                .fetch_one(&pool)
            };
            let preserved = || ("idle".to_owned(), "bound".to_owned(), SID.to_owned());
            let append = |records: &[Value]| {
                let mut transcript = std::fs::read_to_string(&path).unwrap();
                for record in records {
                    let mut record = record.clone();
                    record["sessionId"] = json!(SID);
                    record["timestamp"] = json!(at);
                    transcript += &format!("{record}\n");
                }
                std::fs::write(&path, transcript).unwrap();
            };
            let posting;
            match case {
                IdleScanCase::PendingInput => {
                    use crate::services::turn_orchestrator::queued_head::root_test_support::{human, queue};
                    use crate::services::turn_orchestrator::test_support::admit_v2_fixture;
                    let persistence = shared.queue_persistence_context(&ProviderKind::Claude);
                    let mailbox = shared.mailbox(channel);
                    let writer = mailbox.clone();
                    crate::services::chat::session_termination::probe_after_fence(Box::new(move || Box::pin(async move {
                        admit_v2_fixture(&writer, channel, human(31, 1, "waiting"), &persistence).await.unwrap();
                    })));
                    scan.set_hosted_port(Some(registry));
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(queue(&mailbox).await, [(31, "waiting".to_owned())]);
                    assert_eq!(read_row().await.unwrap(), preserved());
                    assert!(core.world().sessions[0].live);
                    pool.close().await;
                    db.drop().await;
                    return;
                }
                IdleScanCase::WithAgy => {
                    let mut agy = owner.clone();
                    agy.provider = "antigravity".into();
                    agy.channel_id = "812809".into();
                    agy.logical_key = "AgentDesk-antigravity-idle8128".into();
                    let record = idle_bound_execution(&rig, &agy, "81280900000000000000000000000001");
                    let key = format!("antigravity/{}/{NODE}:{}", agy.discord_token_hash, agy.logical_key);
                    std::fs::write(session_host::session_temp_path(&agy.logical_key, "host_kind"), "herdr_core").unwrap();
                    sqlx::query("INSERT INTO sessions (session_key,provider,identity_kind,discord_token_hash,channel_id,instance_id,hosted_execution,status,last_heartbeat) VALUES ($1,'antigravity','discord_channel',$2,$3,$4,$5,'idle',NOW()-INTERVAL '7 hours')")
                        .bind(key).bind(&agy.discord_token_hash).bind(&agy.channel_id).bind(NODE).bind(wire(&record)).execute(&pool).await.unwrap();
                    scan.set_hosted_port(Some(registry));
                }
                IdleScanCase::OrdinaryThread if kind == Some(session_host::HostKind::Rex) => {
                    scan.set_hosted_port(Some(registry));
                    let host = &core;
                    host.world().sessions[0].report("working");
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(read_row().await.unwrap(), preserved());
                    host.world().sessions[0].report("idle");
                    let world = host.shared_world();
                    crate::services::chat::session_termination::probe_after_fence(Box::new(move || Box::pin(async move {
                        world.lock().unwrap().sessions[0].block_label = json!("renamed");
                    })));
                }
                IdleScanCase::RoutineThread | IdleScanCase::CodexRoutine => {
                    use crate::db::turns::{self, TerminalOutcome, TurnReceipt};
                    use crate::services::chat::session_termination::test_turn;
                    use crate::services::tui_o::writer::{actor::Undelivered, host::{OwedView, process_readiness}};
                    let hook = async |status: &str, start: bool| {
                        let body = json!({"session_key":key, "provider":provider, "status":status, "instance_id":NODE,
                            "channel_id":owner.channel_id, "turn_start_nonce":start.then_some("routine")});
                        let query = super::HookSessionQuery { expected_turn_nonce: (!start).then(|| "routine".into()) };
                        let reply = super::hook_session(State(state.clone()), axum::extract::Query(query), Json(serde_json::from_value(body).unwrap()));
                        assert_eq!(reply.await.unwrap().0, StatusCode::OK);
                    };
                    hook("turn_active", true).await;
                    let receipt = TurnReceipt {
                        turn_id: &turns::discord_turn_id(channel_id, 81), channel_id: "812806", agent_id: None,
                        provider, session_key: Some(&key), started_at: Some(&at.to_rfc3339()), consumed_origin_ids: &[],
                        outcome: TerminalOutcome::Completed, confirmed_at: chrono::Utc::now(),
                    };
                    turns::record_native_turn_receipt(&pool, &receipt, None, Some(channel_id)).await.unwrap();
                    assert!(!supported().await);
                    hook("idle", false).await;
                    scan.set_hosted_port(Some(registry));
                    let pending;
                    (posting, pending) = tokio::sync::watch::channel(1);
                    let (writer, published) = tokio::sync::watch::channel(None);
                    let view = OwedView { published, demand: Default::default() };
                    let demand = view.demand.clone();
                    process_readiness().track_owed_for_test(channel_id, view);
                    tokio::spawn(async move {
                        while pending.has_changed().is_ok() {
                            if demand.wanted() {
                                writer.send_replace(Some(Undelivered { asked: demand.asked(), posting: *pending.borrow(), ..Default::default() }));
                            }
                            tokio::task::yield_now().await;
                        }
                    });
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(read_row().await.unwrap(), preserved());
                    posting.send_replace(0);
                    assert!(supported().await);
                    if codex {
                        use std::process::Stdio;
                        use tokio::io::AsyncReadExt;
                        let mut child = tokio::process::Command::new("sh").args(["-c", r#"python3 -c "$1"; exit $?"#, "sh",
                            "import os; os.setsid(); os.write(1,b'x'); os.read(0,1)"])
                            .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
                        let mut ready = child.stdout.take().unwrap();
                        witness_step("command start", ready.read_exact(&mut [0])).await.unwrap();
                        crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                        let running = read_row().await.unwrap();
                        assert!(witness_step("command end", child.wait()).await.unwrap().success());
                        assert_eq!(running, preserved());
                        crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                        assert_eq!(read_row().await.unwrap(), preserved());
                        append(&[json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t2","root_turn_id":"t2"}})]);
                    } else {
                        let token = test_turn::start(&shared, channel, 82, "followup").await;
                        crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                        assert_eq!(read_row().await.unwrap(), preserved());
                        test_turn::finish_naturally(&shared, channel, 82, "followup", &token).await;
                        let event = r#"<event nonce="n" kind="task-notification"><task-notification><task-id>task</task-id><tool-use-id>bg</tool-use-id><status>completed</status></task-notification></event nonce="n">"#;
                        append(&[
                            json!({"type":"assistant","message":{"content":[
                                {"type":"tool_use","id":"bg","name":"Bash","input":{"run_in_background":true}}]}}),
                            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"bg"}]},
                                "toolUseResult":{"backgroundTaskId":"task"}}),
                            json!({"type":"assistant","message":{"content":[{"type":"tool_use","name":"Poll","id":"poll"}]}}),
                            json!({"type":"attachment","attachment":{"type":"poll_events","envelopes":[
                                event.replace("task-notification\"", "repl-eval\""), event.replace(">task<", ">other<")]}}),
                        ]);
                        crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                        assert_eq!(read_row().await.unwrap(), preserved());
                        let notice = if kind.is_none() {
                            json!({"type":"attachment","attachment":{"type":"poll_events","envelopes":[event]}})
                        } else {
                            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"poll"}]},
                                "toolUseResult":{"eventCount":1,"content":format!("<system>nonces: n</system>\n{event}")}})
                        };
                        append(&[notice, end.clone()]);
                    }
                }
                IdleScanCase::OrdinaryThread => {
                    use adk_runtime::services::tui_turn_state::idle_compaction_tests::{manual_compaction, measured_compaction_tail};
                    let mut rows = measured_compaction_tail(SID);
                    rows.insert(0, user.clone());
                    let start = rows.iter().position(|r| r["subtype"] == "compact_boundary").unwrap();
                    let at = chrono::Utc::now() - chrono::Duration::minutes(90);
                    let recent = at + chrono::Duration::minutes(75);
                    for (index, row) in rows.iter_mut().enumerate() {
                        row["timestamp"] = json!(if index < start { at } else { recent });
                    }
                    let write = |records: &[Value]| {
                        let text = records.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
                        std::fs::write(&path, text + "\n").unwrap();
                    };
                    if kind.is_none() {
                        let mut manual = rows[..start].to_vec();
                        manual.extend(manual_compaction().into_iter().map(|mut row| {
                            row["timestamp"] = json!(recent);
                            row["sessionId"] = json!(SID);
                            row
                        }));
                        let mut unknown = rows.clone();
                        let notice = rows.iter().position(|r| r["subtype"] == "informational").unwrap();
                        unknown.insert(notice, json!({"type":"unknown","timestamp":recent,"sessionId":SID}));
                        let mut continued = rows[..notice].to_vec();
                        continued.push(json!({"type":"assistant","timestamp":recent,"sessionId":SID,
                            "message":{"content":"continued"}}));
                        for (name, records) in [
                            ("manual", manual.as_slice()),
                            ("continued", &continued),
                            ("missing notice", &rows[..notice]),
                            ("unknown", &unknown),
                            ("no previous reply", &rows[start..]),
                            ("boundary only", &rows[..=start]),
                        ] {
                            write(records);
                            let result = manual_cleanup().await;
                            assert_eq!(result["preserved_reason"], "idle_terminate_refused", "{name}: {result}");
                            assert!(core.world().sessions[0].live, "{name}");
                        }
                    }
                    write(&rows);
                    scan.set_hosted_port(Some(registry));
                }
                IdleScanCase::External | IdleScanCase::Codex | IdleScanCase::LeftOpenBackgroundRow
                | IdleScanCase::Budget => scan.set_hosted_port(Some(registry)),
                IdleScanCase::Scheduled => {
                    scan.set_hosted_port(Some(registry));
                    let called = |tool: &str, input: Value, minutes: i64| {
                        let at = chrono::Utc::now() - chrono::Duration::minutes(minutes);
                        json!({"type":"assistant","sessionId":SID,"timestamp":at,"message":{"stop_reason":"tool_use",
                            "content":[{"type":"tool_use","id":"schedule","name":tool,"input":input}]}})
                    };
                    let daily = || json!({"cron":"0 9 * * *","recurring":true});
                    let write = |calls: &[Value]| {
                        let calls: String = calls.iter().map(|call| format!("{call}\n")).collect();
                        std::fs::write(&path, format!("{user}\n{calls}{end}\n")).unwrap();
                        crate::services::claude_tui::activity::forget_for_tests(logical);
                    };
                    for call in [
                        called("ScheduleWakeup", json!({"delaySeconds":3000}), 31),
                        called("CronCreate", daily(), 31),
                    ] {
                        write(&[call]);
                        crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                        assert_eq!(read_row().await.unwrap(), preserved());
                    }
                    append(&[user.clone(), end.clone()]);
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(read_row().await.unwrap(), preserved());
                    assert_eq!(closes(), 0);
                    write(&[
                        called("CronCreate", daily(), 9 * 60),
                        called("ScheduleWakeup", json!({"delaySeconds":60}), 120),
                    ]);
                }
                IdleScanCase::RepeatedRefusal => {
                    scan.set_hosted_port(Some(registry));
                    let mut recent = user.clone();
                    recent["timestamp"] = json!(chrono::Utc::now());
                    recent["uuid"] = json!("recent-input");
                    std::fs::write(&path, format!("{user}\n{end}\n{recent}\n")).unwrap();
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    let next = "81280600000000000000000000000002";
                    let mut launch = binding_context::execution_context("claude", NONCE).unwrap();
                    launch.execution_nonce = next.into();
                    let _replacement = binding_context::PreparedIncarnation::create(launch).unwrap();
                    std::fs::write(session_host::session_temp_path(logical, "spawn_nonce"), next).unwrap();
                    crate::services::claude::hosted_turn::hold(next).unwrap();
                    let rebound = idle_bound_execution(&rig, &owner, next);
                    sqlx::query("UPDATE sessions SET hosted_execution = $2 WHERE id = $1")
                        .bind(id).bind(wire(&rebound)).execute(&pool).await.unwrap();
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert!(tui_prompt_dedupe::clear_tmux_runtime_binding(logical));
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(read_row().await.unwrap(), preserved());
                    assert_eq!(closes(), 0);
                    pool.close().await;
                    db.drop().await;
                    return;
                }
                IdleScanCase::Occupied => {
                    let (active, busy) = host_runtime::runtime(&pool).await;
                    host::allow_channels(&active, &[channel_id]).await;
                    let token = host::busy_turn(&active, channel, logical).await;
                    scan.set_hosted_port(Some(busy));
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert!(host::turn_kept(&active, channel, &token).await);
                    assert_eq!(closes(), 0);
                    scan.set_hosted_port(Some(registry));
                    append(&[
                        json!({"type":"user","uuid":"background-user","message":{"role":"user","content":"start it"}}),
                        json!({"type":"assistant","message":{"stop_reason":"tool_use","content":[
                            {"type":"tool_use","id":"bg","name":"Bash","input":{"run_in_background":true}}]}}),
                        json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"bg","content":"running"}]},
                            "toolUseResult":{"backgroundTaskId":"task-1"}}),
                        end.clone(),
                    ]);
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(closes(), 0);
                    assert_eq!(read_row().await.unwrap(), preserved());
                    assert!(supported().await);
                    let notice = "<task-notification>\n<task-id>task-1</task-id>\n<tool-use-id>bg</tool-use-id>\n<status>completed</status>\n</task-notification>";
                    append(&[
                        json!({"type":"user","origin":{"kind":"task-notification","producer":"session-task"},"message":{"content":notice}}),
                        end.clone(),
                    ]);
                }
                IdleScanCase::Unowned => {
                    scan.set_hosted_port(Some(registry.clone()));
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(read_row().await.unwrap(), preserved());

                    let duplicate = host_runtime::shared_on(&pool).await;
                    host::allow_channels(&duplicate, &[channel_id]).await;
                    registry.register("claude".into(), duplicate.clone()).await;
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(read_row().await.unwrap(), preserved());
                    assert_eq!(closes(), 0);
                    host::allow_channels(&shared, &[channel_id + 10]).await;
                    host::allow_channels(&duplicate, &[channel_id + 11]).await;

                    let (active, busy) = host_runtime::runtime(&pool).await;
                    host::allow_channels(&active, &[channel_id + 12]).await;
                    let token = host::nameless_turn(&active, channel).await;
                    scan.set_hosted_port(Some(busy));
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(read_row().await.unwrap(), preserved());
                    assert!(host::mailbox_turn_active(&active, channel).await);
                    assert!(!crate::services::provider::cancel_requested(Some(token.as_ref())));
                    assert_eq!(closes(), 0);
                    scan.set_hosted_port(Some(registry));
                }
                IdleScanCase::RefusedDestroy => {
                    let host = &core;
                    host.world().refuse_destroy = true;
                    scan.set_hosted_port(Some(registry));
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert!(!host.world().sessions[0].destroyed);
                    assert_eq!(read_row().await.unwrap(), preserved());
                    host.world().refuse_destroy = false;
                }
                IdleScanCase::Reappeared => {
                    let host = &core;
                    let world = host.shared_world();
                    crate::services::chat::session_termination::probe_after_fence(Box::new(move || Box::pin(async move {
                        world.lock().unwrap().unseen = 1;
                    })));
                    scan.set_hosted_port(Some(registry));
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(host.world().unseen, 0);
                    assert!(host.world().sessions[0].live);
                    assert_eq!(read_row().await.unwrap(), preserved());
                }
                IdleScanCase::Ended => {
                    core.world().sessions[0].end(None);
                    let (active, busy) = host_runtime::runtime(&pool).await;
                    host::allow_channels(&active, &[channel_id]).await;
                    let token = host::nameless_turn(&active, channel).await;
                    scan.set_hosted_port(Some(busy));
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(read_row().await.unwrap(), preserved());
                    assert!(host::mailbox_turn_active(&active, channel).await);
                    assert!(!crate::services::provider::cancel_requested(Some(token.as_ref())));
                    assert_eq!(closes(), 0);
                    scan.set_hosted_port(Some(registry));
                }
            }
            if kind.is_none() || case == IdleScanCase::External {
                for (stored, managed) in [
                    (externally_owned(&execution, &path, SID), false),
                    (execution.clone(), true),
                ] {
                    sqlx::query("UPDATE sessions SET hosted_execution = $2 WHERE id = $1")
                        .bind(id).bind(wire(&stored)).execute(&pool).await.unwrap();
                    assert_eq!(supported().await, managed);
                    if !managed {
                        crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                        assert_eq!(read_row().await.unwrap(), preserved());
                        assert_eq!(closes(), 0);
                        assert_eq!(core.world().sessions[0].live, case != IdleScanCase::Ended);
                        if case == IdleScanCase::External {
                            pool.close().await;
                            db.drop().await;
                            return;
                        }
                    }
                }
            }
            crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
            {
                let world = core.world();
                assert!(!world.sessions[0].live);
                if core.kind() == session_host::HostKind::Rex {
                    let kept = world.sessions.iter().filter(|it| !it.destroyed).count();
                    assert_eq!((kept, world.beside), (usize::from(beside), beside));
                }
            }
            let expected_closes = usize::from(core.kind() == session_host::HostKind::HerdrCore && case != IdleScanCase::Ended);
            assert_eq!(closes(), expected_closes);
            assert_eq!(read_row().await.unwrap(), ("disconnected".into(), "retired".into(), SID.into()));
            if case == IdleScanCase::WithAgy {
                let state: String = sqlx::query_scalar("SELECT hosted_execution->>'state' FROM sessions WHERE provider='antigravity'").fetch_one(&pool).await.unwrap();
                assert_eq!(state, "bound");
            }
            if kind.is_some() {
                pool.close().await;
                db.drop().await;
                return;
            }
            let selectors = crate::db::dispatched_sessions::load_provider_session_ids_pg(
                &pool, &key, Some("claude"),
            ).await.unwrap().unwrap();
            assert_eq!(selectors.claude_session_id.as_deref(), Some(SID));
            assert_eq!(selectors.raw_provider_session_id.as_deref(), Some(SID));
            if case == IdleScanCase::Budget {
                let untouched: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM sessions WHERE instance_id = $1 AND status = 'idle'
                     AND hosted_execution->>'schema' = '99'",
                )
                .bind(NODE).fetch_one(&pool).await.unwrap();
                assert_eq!(untouched, 65);
            }
            crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
            assert_eq!(closes(), expected_closes);
            assert!(!supported().await);
            if thread {
                use crate::db::dispatched_sessions::{
                    delete_stale_thread_cleanup_row_pg, hosted_execution::load_cleanup_row_pg,
                    load_stale_thread_cleanup_rows_pg,
                };

                sqlx::query("UPDATE sessions SET last_heartbeat=NOW()-INTERVAL '6 days 23 hours' WHERE id=$1")
                    .bind(id).execute(&pool).await.unwrap();
                let row = load_cleanup_row_pg(&pool, id).await.unwrap().unwrap();
                assert!(!delete_stale_thread_cleanup_row_pg(&pool, &row).await.unwrap());
                assert!(load_stale_thread_cleanup_rows_pg(&pool).await.unwrap()
                    .iter().any(|(candidate, retained)| candidate.id == id && *retained));
                sqlx::query("UPDATE sessions SET last_heartbeat=NOW()-INTERVAL '7 days 1 second' WHERE id=$1")
                    .bind(id).execute(&pool).await.unwrap();
                assert_eq!(
                    delete_stale_thread_cleanup_row_pg(&pool, &row).await.unwrap(),
                    routine
                );
            }
            pool.close().await;
            db.drop().await;
        });
}

#[test]
fn force_kill_audits_the_resolved_target_and_verified_actor_once_pg() {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    let runtime = runtime.enable_all().build().unwrap();
    crate::services::provider::cancel_token_cleanup::executor::with_real_pid_kill(|| {
        runtime.block_on(audited_process_force_kills())
    });
}

async fn audited_process_force_kills() {
    use crate::services::process::reaping::CommandReapExt;
    use axum::body::Body;
    use std::process::{Command, Stdio};
    use tower::ServiceExt;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    let (shared, registry) = host_runtime::runtime(&pool).await;
    let mut state = pg_route_state(pool.clone(), None);
    state.health_registry = Some(registry);
    for (index, (authenticated, outcome)) in [
        (false, "completed"),
        (true, "completed"),
        (true, "incomplete"),
    ]
    .into_iter()
    .enumerate()
    {
        let channel = 864_600_000_000_000_100 + index as u64;
        let key = format!("fixture:AgentDesk-claude-audit-{index}");
        let turn = crate::domain::ids::ChannelId::new(channel);
        let token = host::nameless_turn(&shared, turn).await;
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, active_turn_nonce,
                                   thread_channel_id, last_heartbeat)
             VALUES ($1, 'claude', 'turn_active', $2, $3, NOW())",
        )
        .bind(&key)
        .bind(token.turn_nonce())
        .bind(channel.to_string())
        .execute(&pool)
        .await
        .unwrap();
        if outcome == "incomplete" {
            sqlx::query("ALTER TABLE sessions ADD CHECK (status <> 'disconnected') NOT VALID")
                .execute(&pool)
                .await
                .unwrap();
        }
        Arc::make_mut(&mut state.config).server.auth_token =
            authenticated.then(|| "fixture-bearer".into());
        let app =
            crate::server::routes::compose_api_router(state.clone()).with_state(state.clone());
        let force_kill = async |target: &str| {
            let mut request = axum::http::Request::post(format!("/sessions/{target}/force-kill"))
                .header("content-type", "application/json")
                .header("X-Agent-Id", "unverified-claim");
            if authenticated {
                request = request.header("authorization", "Bearer fixture-bearer");
            }
            let body = Body::from(r#"{"reason":"private operator note"}"#);
            let response = app.clone().oneshot(request.body(body).unwrap());
            response.await.unwrap().status()
        };
        let audits = async || -> Vec<(String, String, String, serde_json::Value)> {
            sqlx::query_as(
                "SELECT entity_type, entity_id, actor, detail FROM audit_logs
                 WHERE action = 'force_kill' ORDER BY id",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
        };
        assert_eq!(force_kill("missing:absent").await, StatusCode::NOT_FOUND);
        assert_eq!(force_kill(&key).await, StatusCode::CONFLICT);
        assert!(host::mailbox_turn_active(&shared, turn).await);
        assert_eq!(audits().await.len(), index, "a refusal is not audited");

        let mut child = Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn_reaping()
            .unwrap();
        token.store_child_pid(child.id());
        let (expected, stored) = match outcome {
            "completed" => (StatusCode::OK, "disconnected"),
            _ => (StatusCode::CONFLICT, "turn_active"),
        };
        assert_eq!(force_kill(&key).await, expected, "{outcome}");
        assert!(!child.wait().unwrap().success(), "{outcome}");
        assert_eq!(dispatched_row(&pool, &key).await["status"], stored);
        let mut detail = serde_json::json!({"session_key": key, "channel_id": channel.to_string(), "outcome": outcome});
        let actor = if authenticated {
            "api:server-admin"
        } else {
            detail["auth_strength"] = serde_json::json!("none");
            "api:unverified:unverified-claim"
        };
        let rows = audits().await;
        assert_eq!(rows.len(), index + 1, "{outcome}");
        assert_eq!(rows[index], ("session".into(), key, actor.into(), detail));
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn fenced_late_hook_skips_the_status_change_hook_pg() {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate_with_max_connections(4).await;
    let key = format!(
        "{}:AgentDesk-claude-7335",
        crate::services::platform::hostname_short()
    );
    let seed = "INSERT INTO sessions (session_key, provider, status, active_turn_nonce,
                  hosted_execution, last_heartbeat)
                VALUES ($1, 'claude', 'disconnected', 't1', '{\"state\":\"retired\"}',
                        NOW() - INTERVAL '1 hour')";
    sqlx::query(seed).bind(&key).execute(&pool).await.unwrap();
    let state = pg_route_state(pool.clone(), None);
    let read = "SELECT status || '/' || active_turn_nonce || '/'
                  || (last_heartbeat < NOW() - INTERVAL '30 minutes')::TEXT
                FROM sessions WHERE session_key = $1";
    for (nonce, row) in [
        (None, "disconnected/t1/true"),
        (Some("t2"), "turn_active/t2/false"),
    ] {
        let body = serde_json::json!({"session_key": key, "provider": "claude", "status": "working",
            "turn_start_nonce": nonce});
        let body = serde_json::from_value(body).unwrap();
        let answer = super::hook_session(
            State(state.clone()),
            axum::extract::Query(Default::default()),
            Json(body),
        );
        assert_eq!(answer.await.unwrap().0, StatusCode::OK);
        let seen: String = sqlx::query_scalar(read)
            .bind(&key)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(seen.as_str(), row, "{nonce:?}");
    }
    pg_db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn idle_cleanup_refuses_missing_and_future_host_proof_without_mutation_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let state = pg_route_state(pool.clone(), None);
    for (case, proof) in [
        ("missing", None),
        (
            "future",
            Some(serde_json::json!({"schema":99,"state":"bound"})),
        ),
    ] {
        let key = format!("fixture:AgentDesk-claude-{case}");
        sqlx::query("INSERT INTO sessions (session_key, provider, status, last_heartbeat, hosted_execution, claude_session_id)
                      VALUES ($1, 'claude', 'idle', NOW() - INTERVAL '8 hours', $2, 'saved')")
            .bind(&key).bind(proof).execute(&pool).await.unwrap();
        let before = dispatched_row(&pool, &key).await;
        let (status, Json(body)) = super::cleanup_idle_session(
            State(state.clone()),
            Default::default(),
            Path(key.clone()),
            Json(serde_json::from_value(serde_json::json!({})).unwrap()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{case}: {body}");
        assert!(
            body["preserved_reason"].as_str().is_some(),
            "{case}: {body}"
        );
        assert_ne!(body["hosted_terminated"], true, "{case}: {body}");
        assert_eq!(dispatched_row(&pool, &key).await, before);
    }
    pool.close().await;
    db.drop().await;
}

async fn dispatched_row(pool: &sqlx::PgPool, key: &str) -> serde_json::Value {
    sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s WHERE session_key = $1")
        .bind(key)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn resume_keeps_selector_if_named_host_cannot_be_verified_pg() {
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::status::resume_ports;
    use crate::services::session_resume::{
        ResumePreviousOptions, ResumeRebindError, perform_resume_rebind,
    };
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (_, registry) = host_runtime::runtime(&pool).await;
    let channel = crate::domain::ids::ChannelId::new(812980);
    for (case, proof) in [
        ("absent", None),
        (
            "future",
            Some(serde_json::json!({"schema":99,"state":"bound"})),
        ),
    ] {
        let logical = format!("AgentDesk-claude-resume-{case}");
        let key = format!("fixture:{logical}");
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, hosted_execution,
                                           claude_session_id, raw_provider_session_id)
                     VALUES ($1, 'claude', 'idle', $2, 'kept', 'raw-kept')",
        )
        .bind(&key)
        .bind(proof)
        .execute(&pool)
        .await
        .unwrap();
        let before = dispatched_row(&pool, &key).await;
        let opts = ResumePreviousOptions {
            session_id: Some("81280600-0000-0000-0000-000000000001".into()),
            cwd: None,
        };
        let result = perform_resume_rebind(
            &pool,
            resume_ports(Some(&registry)),
            &key,
            Some(ProviderKind::Claude),
            Some(channel),
            &logical,
            &opts,
        )
        .await;
        assert!(
            matches!(result, Err(ResumeRebindError::HostUnsupported(_))),
            "{case}: {result:?}"
        );
        assert_eq!(dispatched_row(&pool, &key).await, before);
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn resume_refuses_a_session_whose_runtime_runs_another_session_pg() {
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::status::resume_ports;
    use crate::services::session_resume::{
        ResumePreviousOptions, ResumeRebindError, perform_resume_rebind,
    };
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (shared, registry) = host_runtime::runtime(&pool).await;
    let logical = "AgentDesk-claude-other-episode";
    let key = format!("fixture:{logical}");
    let channel = crate::domain::ids::ChannelId::new(812981);
    sqlx::query("INSERT INTO sessions (session_key, provider, status, claude_session_id, raw_provider_session_id)
                 VALUES ($1, 'claude', 'idle', 'saved', 'raw-saved')")
        .bind(&key).execute(&pool).await.unwrap();
    host::allow_channels(&shared, &[channel.get()]).await;
    let token = host::busy_turn(&shared, channel, "AgentDesk-claude-live-incarnation").await;
    let before = dispatched_row(&pool, &key).await;
    let opts = ResumePreviousOptions {
        session_id: Some("81280600-0000-0000-0000-000000000001".into()),
        cwd: None,
    };
    let result = perform_resume_rebind(
        &pool,
        resume_ports(Some(&registry)),
        &key,
        Some(ProviderKind::Claude),
        Some(channel),
        logical,
        &opts,
    )
    .await;
    assert!(
        matches!(result, Err(ResumeRebindError::ActiveTurn)),
        "{result:?}"
    );
    assert!(host::turn_kept(&shared, channel, &token).await);
    assert_eq!(dispatched_row(&pool, &key).await, before);
    pool.close().await;
    db.drop().await;
}
