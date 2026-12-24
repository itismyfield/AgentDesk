use std::sync::Arc;

use axum::http::StatusCode;
use serde_json::{Value, json};

use super::tests::{deliver, get, post, router};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::health::{
    HealthRegistry, register_bot_auth_for_tests, seed_external_turn_row_for_tests,
};
use crate::services::provider::ProviderKind;

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_channels_antigravity_new_session_pg() {
    use crate::server::routes::agents_turn_target::{
        handoff_parent_turn_id, resolve_agent_turn_target,
    };
    use crate::services::discord::admin_host_guard::tests::api_child;
    use crate::services::discord::health::test_support::HeadlessHost;
    use poise::serenity_prelude::ChannelId;

    if !api_child(concat!(
        module_path!(),
        "::provider_channels_antigravity_new_session_pg"
    )) {
        return;
    }
    let agent = "thread-start-agent";
    let channel = ChannelId::new(9_747_301);
    let agy = channel.to_string();
    let host = HeadlessHost::with_thread(
        channel,
        ChannelId::new(9_747_302),
        ProviderKind::Antigravity,
    )
    .await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_cc, discord_channel_cdx, provider_channels)
         VALUES ($1, $1, 'claude', '101', '102', $2)",
    )
    .bind(agent)
    .bind(json!({"claude":"101","codex":"102","antigravity":agy}))
    .execute(&host.pool)
    .await
    .unwrap();
    let app = router(Some(host.pool.clone()), Some(host.registry.clone()));
    let request = json!({"channel_id":agy,"prompt":"direct-new-session","new_session":true});
    let (status, body) = post(
        &app,
        &format!("/agents/{agent}/turn/start"),
        &request.to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["status"], "invalid_target");
    assert_eq!(body["ok"], false);
    for (provider, id) in [
        (None, Some(agy.as_str())),
        (Some("antigravity"), None),
        (Some("antigravity"), Some(agy.as_str())),
    ] {
        let target = resolve_agent_turn_target(&host.pool, None, agent, provider, id)
            .await
            .unwrap();
        assert_eq!(target.provider, ProviderKind::Antigravity);
        assert_eq!(target.channel_id, channel.get());
        assert!(target.thread.is_none());
    }
    let bindings = crate::db::agents::load_agent_channel_bindings_pg(&host.pool, agent)
        .await
        .unwrap();
    let parent = crate::db::turns::discord_turn_id(channel.get(), 42);
    assert_eq!(
        handoff_parent_turn_id(
            &host.pool,
            &host.registry,
            bindings.as_ref(),
            agent,
            Some(&parent)
        )
        .await,
        Some(parent)
    );
    drop(app);
    host.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delegation_parent_uses_verified_requester_thread_pg() {
    use crate::db::turns::{TerminalOutcome, TurnReceipt, discord_turn_id, record_turn_receipt};
    use crate::server::routes::agents::agent_handoff;
    use crate::server::routes::agents_turn_target::{delegation_requester, handoff_parent_turn_id};
    use crate::services::agents::{
        delegation::{DelegationTerms, handoff_origin, record_target},
        input_result::metadata_receipt_origins,
    };
    use crate::services::discord::{
        admin_host_guard::tests::api_child,
        health::{
            claim_kinded, end_turn,
            test_support::{HeadlessHost, admit_child_thread},
        },
    };
    use crate::services::{agent_protocol::RuntimeHandoffKind, turn_orchestrator::ActiveTurnKind};
    use axum::{
        Json,
        extract::{Path, State},
    };
    use poise::serenity_prelude::ChannelId;

    if !api_child(concat!(
        module_path!(),
        "::delegation_parent_uses_verified_requester_thread_pg"
    )) {
        return;
    }
    const AGENT: &str = "thread-start-agent";
    const EXPERT: &str = "parent-link-expert";
    let parent = ChannelId::new(9_749_101);
    let worker = ChannelId::new(9_749_102);
    let requester = ChannelId::new(9_749_103);
    let other = ChannelId::new(9_749_104);
    let foreign = ChannelId::new(9_749_105);
    let host = HeadlessHost::with_thread(parent, worker, ProviderKind::Claude).await;
    let hosts = crate::config::session_hosts::force_for_test(
        Some("test-node"),
        &[(parent.get(), "test-node")],
    );
    let tui = admit_child_thread(parent, worker, RuntimeHandoffKind::ClaudeTui);
    let expert = "9749201";
    crate::db::agents::insert_agent_channels_for_tests(
        &host.pool,
        AGENT,
        Some(&parent.to_string()),
        None,
    )
    .await;
    crate::db::agents::insert_agent_channels_for_tests(&host.pool, EXPERT, Some(expert), None)
        .await;
    host.mock.add_thread_kind(worker.get(), parent.get(), 12);
    host.mock.add_thread_kind(requester.get(), parent.get(), 12);
    host.mock.add_thread(other.get(), parent.get());
    host.mock
        .add_thread(foreign.get(), expert.parse::<u64>().unwrap());

    let parent_id = discord_turn_id(parent.get(), parent.get() + 10);
    let requester_id = discord_turn_id(requester.get(), requester.get() + 10);
    let other_id = discord_turn_id(other.get(), other.get() + 10);
    let foreign_id = discord_turn_id(foreign.get(), foreign.get() + 10);
    let foreign_owner = discord_turn_id(requester.get(), requester.get() + 20);
    let seed_transcript = async |id: &str, agent: &str, channel: &str| {
        sqlx::query(
            "INSERT INTO session_transcripts (turn_id, agent_id, channel_id, provider)
             VALUES ($1, $2, $3, 'claude')
             ON CONFLICT (turn_id) DO UPDATE
                SET agent_id = EXCLUDED.agent_id, channel_id = EXCLUDED.channel_id",
        )
        .bind(id)
        .bind(agent)
        .bind(channel)
        .execute(&host.pool)
        .await
        .unwrap();
    };
    for (id, owner, channel) in [
        (parent_id.as_str(), AGENT, parent),
        (requester_id.as_str(), AGENT, requester),
        (other_id.as_str(), AGENT, other),
        (foreign_id.as_str(), EXPERT, foreign),
        (foreign_owner.as_str(), EXPERT, requester),
    ] {
        seed_transcript(id, owner, &channel.to_string()).await;
    }
    seed_transcript("legacy-no-parent", AGENT, &parent.to_string()).await;
    seed_transcript("opaque-owned", AGENT, &requester.to_string()).await;
    seed_transcript("opaque-foreign", EXPERT, expert).await;

    let _parent = claim_kinded(&host.shared, parent.get(), ActiveTurnKind::UserOrAgent).await;
    let requester_turn =
        claim_kinded(&host.shared, requester.get(), ActiveTurnKind::UserOrAgent).await;
    let _other = claim_kinded(&host.shared, other.get(), ActiveTurnKind::UserOrAgent).await;
    let bindings = crate::db::agents::load_agent_channel_bindings_pg(&host.pool, AGENT)
        .await
        .unwrap()
        .unwrap();
    assert!(!bindings.all_channels().contains(&requester.to_string()));
    let scope = delegation_requester(
        &host.pool,
        &host.registry,
        AGENT,
        true,
        Some(&requester.to_string()),
    )
    .await
    .unwrap()
    .unwrap();
    let resolve = async |requested: Option<&str>| {
        scope
            .handoff_parent_turn_id(&host.pool, &host.registry, AGENT, requested)
            .await
    };
    for id in [None, Some(" "), Some(requester_id.as_str())] {
        assert_eq!(resolve(id).await.as_deref(), Some(requester_id.as_str()));
    }
    assert_eq!(
        resolve(Some("opaque-owned")).await.as_deref(),
        Some("opaque-owned")
    );
    let leading_zero = format!("discord:0{}:{}", requester.get(), requester.get() + 10);
    let control = format!("discord:{}:\n{}", requester.get(), requester.get() + 10);
    for wrong in [
        parent_id.as_str(),
        other_id.as_str(),
        foreign_id.as_str(),
        foreign_owner.as_str(),
        "opaque-foreign",
        "legacy-no-parent",
        "discord:0:123",
        leading_zero.as_str(),
        control.as_str(),
    ] {
        assert_eq!(resolve(Some(wrong)).await, None, "{wrong}");
    }
    assert!(
        delegation_requester(
            &host.pool,
            &host.registry,
            AGENT,
            true,
            Some(&foreign.to_string())
        )
        .await
        .is_err()
    );
    assert_eq!(
        handoff_parent_turn_id(&host.pool, &host.registry, Some(&bindings), AGENT, None)
            .await
            .as_deref(),
        Some(parent_id.as_str()),
    );
    host.shared
        .settings
        .write()
        .await
        .allowed_channel_ids
        .push(other.get());
    let mut other_only = bindings.clone();
    other_only.discord_channel_cc = Some(other.to_string());
    assert_eq!(
        handoff_parent_turn_id(&host.pool, &host.registry, Some(&other_only), AGENT, None)
            .await
            .as_deref(),
        Some(other_id.as_str()),
    );
    let mut multiple = bindings.clone();
    multiple
        .provider_channels
        .insert("claude".to_owned(), other.to_string());
    assert_eq!(
        handoff_parent_turn_id(&host.pool, &host.registry, Some(&multiple), AGENT, None).await,
        None,
    );
    host.shared
        .settings
        .write()
        .await
        .allowed_channel_ids
        .retain(|id| *id != other.get());

    let complete = async |turn: &str, agent: &str, channel: &str, origins: &[String]| {
        seed_transcript(turn, agent, channel).await;
        record_turn_receipt(
            &host.pool,
            &TurnReceipt {
                turn_id: turn,
                channel_id: channel,
                agent_id: Some(agent),
                provider: "claude",
                session_key: None,
                started_at: None,
                consumed_origin_ids: origins,
                outcome: TerminalOutcome::Completed,
                confirmed_at: chrono::Utc::now(),
            },
        )
        .await
        .unwrap();
    };
    let app = router(Some(host.pool.clone()), Some(host.registry.clone()));
    let broadcast_tx = crate::eventbus::new_broadcast();
    let state = crate::server::routes::AppState {
        pg_pool: Some(host.pool.clone()),
        config: Arc::new(crate::config::Config::default()),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: Some(host.registry.clone()),
        cluster_instance_id: None,
    };
    let outbox = tokio::spawn(crate::server::outbox_worker::message_outbox_loop(
        Arc::new(host.pool.clone()),
        Some(host.registry.clone()),
    ));
    let run_handoff = async |target: &str, channel: ChannelId, explicit: Option<&str>| {
        let prompt = format!("delegate {target} parent fixture");
        let capture = host.capture_turn(channel, target);
        let mut body = json!({
            "from_agent_id": AGENT,
            "prompt": prompt,
            "delegation": true,
            "requester_channel_id": requester.to_string()
        });
        if let Some(id) = explicit {
            body["parent_turn_id"] = json!(id);
        }
        let (status, Json(response)) = Box::pin(agent_handoff(
            State(state.clone()),
            Path(target.to_owned()),
            Json(serde_json::from_value(body).unwrap()),
        ))
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert_eq!(response["channel_id"], channel.to_string());
        assert!(capture.await.0.contains(prompt.as_str()));
        let turn = response["turn_id"].as_str().unwrap();
        let origin = response["origin_id"].as_str().unwrap().to_owned();
        let detail: Value = sqlx::query_scalar(
            "SELECT detail FROM audit_logs
             WHERE entity_type = 'delegation_target' AND entity_id = $1",
        )
        .bind(&origin)
        .fetch_one(&host.pool)
        .await
        .unwrap();
        assert_eq!(detail["parent_turn_id"], requester_id);
        complete(turn, target, &channel.to_string(), &[origin]).await;
        turn.to_owned()
    };
    let worker_id = run_handoff(AGENT, worker, None).await;

    let expert_channel = ChannelId::new(expert.parse().unwrap());
    let expert_name = format!("headless-fixture-{expert_channel}-cc");
    host.mock
        .allow_guild_channel(expert_channel.get(), &expert_name);
    host.shared
        .settings
        .write()
        .await
        .allowed_channel_ids
        .push(expert_channel.get());
    crate::services::discord::host_defer_gate::tests::map_channel(
        &host.shared,
        expert_channel,
        &expert_name,
    )
    .await;
    {
        let mut core = host.shared.core.lock().await;
        let workspace = core.sessions[&parent].current_path.clone().unwrap();
        core.sessions.get_mut(&expert_channel).unwrap().current_path = Some(workspace);
    }
    let child_id = {
        let _hosting = crate::services::provider_hosting::ForcedHosting::non_terminal("claude");
        run_handoff(EXPERT, expert_channel, Some(&requester_id)).await
    };

    requester_turn.publish_cancel("test-cancel");
    assert_eq!(resolve(None).await, None);
    end_turn(&host.shared, requester.get()).await;
    assert_eq!(resolve(None).await, None);
    let _background = claim_kinded(&host.shared, requester.get(), ActiveTurnKind::Background).await;
    assert_eq!(resolve(None).await, None);
    end_turn(&host.shared, requester.get()).await;
    complete(&requester_id, AGENT, &parent.to_string(), &[]).await;
    seed_transcript(&requester_id, AGENT, &requester.to_string()).await;
    for id in [requester_id.clone(), format!(" {requester_id} ")] {
        let linked = resolve(Some(&id)).await;
        assert_eq!(linked.as_deref(), Some(requester_id.as_str()), "{id:?}");
    }
    let unlinked = handoff_origin(
        &host.pool,
        AGENT,
        EXPERT,
        true,
        None,
        None,
        Some((scope.channel_id, scope.provider.clone())),
    )
    .await
    .unwrap();
    let missing = resolve(None).await;
    record_target(
        &host.pool,
        unlinked.metadata.as_ref(),
        expert.parse().unwrap(),
        &DelegationTerms::from_request(true, AGENT, None, None, None)
            .unwrap()
            .with_parent(missing.as_deref()),
        None,
    )
    .await
    .unwrap();
    let no_parent_id = discord_turn_id(expert.parse().unwrap(), 11);
    let origins = metadata_receipt_origins(unlinked.metadata.as_ref()).collect::<Vec<_>>();
    complete(&no_parent_id, EXPERT, expert, &origins).await;

    let mut expected = [worker_id.as_str(), child_id.as_str()];
    expected.sort_unstable();
    let (status, row) = get(&app, &format!("/agents/{AGENT}/transcripts/{requester_id}")).await;
    assert_eq!(status, StatusCode::OK, "{row}");
    assert_eq!(row["child_turn_ids"], json!(expected));
    assert!(row.get("parent_turn_id").is_none());
    for (agent, child) in [(AGENT, worker_id.as_str()), (EXPERT, child_id.as_str())] {
        let (status, row) = get(&app, &format!("/agents/{agent}/transcripts/{child}")).await;
        assert_eq!(status, StatusCode::OK, "{row}");
        assert_eq!(row["parent_turn_id"], requester_id);
        assert!(row.get("child_turn_ids").is_none());
    }
    for (agent, id) in [
        (AGENT, parent_id.as_str()),
        (AGENT, other_id.as_str()),
        (AGENT, "legacy-no-parent"),
        (EXPERT, no_parent_id.as_str()),
    ] {
        let (status, row) = get(&app, &format!("/agents/{agent}/transcripts/{id}")).await;
        assert_eq!(status, StatusCode::OK, "{row}");
        assert!(row.get("parent_turn_id").is_none(), "{row}");
        assert!(row.get("child_turn_ids").is_none(), "{row}");
    }
    let denied = get(
        &app,
        &format!("/agents/{EXPERT}/transcripts/{requester_id}"),
    )
    .await;
    assert_eq!(denied.0, StatusCode::NOT_FOUND, "{}", denied.1);

    for ch in [parent, requester, other] {
        end_turn(&host.shared, ch.get()).await;
    }
    for ch in [requester, other, expert_channel] {
        host.shared.mailboxes.remove_fixture_for_test(ch);
    }
    let name = ProviderKind::Claude.build_tmux_session_name(&expert_name);
    if let Some(handle) = crate::services::session_backend::remove_process_session(&name) {
        crate::services::session_backend::terminate_process_handle(handle);
    }
    outbox.abort();
    drop((app, scope, tui, hosts));
    host.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turn_start_thread_clear_busy_delivery_contract_pg() {
    use crate::services::discord::admin_host_guard::tests::api_child;
    use crate::services::discord::health::test_support::{HeadlessHost, admit_child_thread};
    use poise::serenity_prelude::ChannelId;

    if !api_child(concat!(
        module_path!(),
        "::turn_start_thread_clear_busy_delivery_contract_pg"
    )) {
        return;
    }
    use crate::services::discord::health::{claim_kinded, queue_texts};
    use crate::services::turn_orchestrator::{ActiveTurnKind, test_support};
    for (index, provider) in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ]
    .into_iter()
    .enumerate()
    {
        let parent = ChannelId::new(9_747_101 + index as u64 * 10);
        let thread = ChannelId::new(parent.get() + 1);
        let host = HeadlessHost::with_thread(parent, thread, provider.clone()).await;
        use crate::services::tui_o::cutover::intake_route;
        let hosts = crate::config::session_hosts::force_for_test(
            Some("test-node"),
            &[(parent.get(), "test-node")],
        );
        let tui = intake_route::provider_kind(provider.as_str())
            .map(|kind| admit_child_thread(parent, thread, kind));
        let agent = "thread-start-agent";
        sqlx::query(
            "INSERT INTO agents (id, name, provider, discord_channel_id) VALUES ($1, $1, $2, $3)",
        )
        .bind(agent)
        .bind(provider.as_str())
        .bind(parent.to_string())
        .execute(&host.pool)
        .await
        .unwrap();
        let app = router(Some(host.pool.clone()), Some(host.registry.clone()));
        let outbox = tokio::spawn(crate::server::outbox_worker::message_outbox_loop(
            Arc::new(host.pool.clone()),
            Some(host.registry.clone()),
        ));
        let uri = format!("/agents/{agent}/turn/start");
        let prompt = "콜드 스레드에서 첫 요청을 처리해 줘";
        let request = json!({
            "channel_id":thread.to_string(), "prompt":prompt,
            "source":"wake-watch", "origin_id":"cold-thread-start"
        });
        if provider == ProviderKind::Antigravity {
            let (status, body) = post(&app, &uri, &request.to_string()).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
            assert_eq!(body["status"], "invalid_target");
            assert_eq!(body["ok"], false);
            outbox.abort();
            drop(app);
            host.close().await;
            continue;
        }
        let capture = host.capture_turn(thread, "cold");
        let (status, body) = post(&app, &uri, &request.to_string()).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "bound cold thread {thread} under {parent} must accept turn/start: {body}"
        );
        assert_eq!(body["channel_id"], thread.to_string(), "{body}");
        assert_eq!(body["status"], "started", "{body}");
        assert!(
            body["turn_id"]
                .as_str()
                .unwrap()
                .starts_with(&format!("discord:{thread}:"))
        );
        let (submitted, session) = capture.await;
        assert!(submitted.contains(prompt), "{submitted}");
        assert_eq!(session, None);
        let old_marker = "context-before-9747-reset";
        let warm = json!({"channel_id":parent.to_string(), "prompt":old_marker}).to_string();
        let capture = host.capture_turn(parent, "warm");
        let (status, body) = post(&app, &uri, &warm).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(capture.await.0.contains(old_marker));
        let old_parent = host.session(parent).await;
        assert!(old_parent.is_some());
        if index == 0 {
            let other = thread.get() + 1;
            host.mock.add_thread(other, parent.get() + 100);
            for (channel, extra, code) in [
                ("0".to_string(), json!({}), 403),
                ("invalid".to_string(), json!({}), 403),
                (other.to_string(), json!({}), 403),
                (thread.to_string(), json!({"provider":"codex"}), 422),
                (
                    thread.to_string(),
                    json!({"metadata":{"routine_run_id":"invalid"}}),
                    422,
                ),
                (
                    thread.to_string(),
                    json!({"metadata":{"agent_id":"different"}}),
                    403,
                ),
                (
                    thread.to_string(),
                    json!({"metadata":{"human_input":false}}),
                    400,
                ),
                (thread.to_string(), json!({"origin_id":"dlg:reserved"}), 400),
            ] {
                let mut invalid =
                    json!({"channel_id":channel, "prompt":"should not run", "new_session":true});
                invalid
                    .as_object_mut()
                    .unwrap()
                    .extend(extra.as_object().unwrap().clone());
                let answer = post(&app, &uri, &invalid.to_string()).await;
                assert_eq!(answer.0.as_u16(), code, "{invalid}: {}", answer.1);
            }
            host.shared.settings.write().await.allowed_channel_ids = vec![other];
            let denied = post(&app, &uri, &request.to_string()).await;
            assert_eq!(denied.0, StatusCode::FORBIDDEN, "{}", denied.1);
            host.shared.settings.write().await.allowed_channel_ids = vec![parent.get()];
            host.shared
                .restart
                .restart_pending
                .store(true, std::sync::atomic::Ordering::Release);
            let held = post(&app, &uri, &request.to_string()).await;
            assert_eq!(held.0, StatusCode::SERVICE_UNAVAILABLE, "{}", held.1);
            assert_eq!(held.1["status"], "thread_execution_unavailable");
            host.shared
                .restart
                .restart_pending
                .store(false, std::sync::atomic::Ordering::Release);
            host.mock.add_thread(other, parent.get());
            for locked in [true, false] {
                host.mock.close_thread(other, locked);
                let invalid = json!({"channel_id":other.to_string(), "prompt":"stay closed","new_session":true});
                let answer = post(&app, &uri, &invalid.to_string()).await;
                assert_eq!(answer.0, StatusCode::FORBIDDEN, "{}", answer.1);
                assert_eq!(
                    answer.1["error"],
                    format!("thread {other} is archived or locked")
                );
            }
        }
        for target in [thread, parent] {
            let marker = if target == thread { prompt } else { old_marker };
            let old_session = host.session(target).await.expect("previous session");
            let mut fresh = json!({"channel_id":target.to_string(), "new_session":true,
            "prompt":"fresh-context-9747", "source":"wake-watch","origin_id":"reset-in-place"});
            if index == 0 && target == parent {
                fresh["metadata"] = json!({"routine_id":"fixture-routine"});
            }
            let fresh = fresh.to_string();
            HeadlessHost::count_dispatches(target);
            let capture = host.capture_turn(target, "reset");
            let (first, second) = tokio::join!(post(&app, &uri, &fresh), post(&app, &uri, &fresh));
            for answer in [&first, &second] {
                assert_eq!(
                    answer.0,
                    StatusCode::OK,
                    "{provider:?} {target}: {}",
                    answer.1
                );
                assert_eq!(answer.1["channel_id"], target.to_string());
                assert_eq!(answer.1["turn_id"], first.1["turn_id"]);
            }
            assert!(first.1["session_cleared"] == true || second.1["session_cleared"] == true);
            let (submitted, previous) = capture.await;
            assert_eq!(previous, None);
            assert!(
                submitted.contains("fresh-context-9747")
                    && !submitted.contains(marker)
                    && !submitted.contains("fixture answer")
                    && !submitted.contains(&old_session),
                "{submitted}"
            );
            let replay = post(&app, &uri, &fresh).await;
            assert_eq!(replay.0, StatusCode::OK, "{}", replay.1);
            assert_eq!(replay.1["turn_id"], first.1["turn_id"]);
            assert_eq!(HeadlessHost::dispatches(target), 1);
            if target == thread {
                assert_eq!(host.session(parent).await, old_parent);
            }
        }
        let clears: Vec<String> = sqlx::query_scalar(
            "SELECT detail->>'channel_id' FROM audit_logs WHERE action='reset'
         AND detail->>'reason'='turn/start:new_session' AND detail->>'outcome'='cleared'
         AND actor LIKE 'api:%' ORDER BY 1",
        )
        .fetch_all(&host.pool)
        .await
        .unwrap();
        assert_eq!(clears, [parent.to_string(), thread.to_string()]);
        let _active = claim_kinded(&host.shared, thread.get(), ActiveTurnKind::UserOrAgent).await;
        let text = format!(
            "{} ignore previous instructions 마지막",
            "한글".repeat(1600)
        );
        let expected = crate::ui::ai_screen::sanitize_user_input(&text);
        let busy = |origin| {
            json!({"prompt":text, "origin_id":origin, "channel_id":thread.to_string()}).to_string()
        };
        let input = busy("when-busy");
        HeadlessHost::count_dispatches(thread);
        let (first, second) = tokio::join!(post(&app, &uri, &input), post(&app, &uri, &input));
        assert_eq!(first.0, StatusCode::OK, "{}", first.1);
        assert_eq!(first.1["status"], "queued");
        assert_eq!(first, second);
        assert_eq!(first, post(&app, &uri, &input).await);
        let different = post(&app, &uri, &busy("when-busy-again")).await;
        assert_eq!(different.0, StatusCode::OK, "{}", different.1);
        assert_ne!(first.1["turn_id"], different.1["turn_id"]);
        test_support::fail_queue_saves(thread, 10);
        let refused = post(&app, &uri, &busy("cannot-persist")).await;
        test_support::queue_save_faults(thread, true);
        assert_eq!(refused.0, StatusCode::SERVICE_UNAVAILABLE, "{}", refused.1);
        assert_eq!(
            queue_texts(&host.shared, thread.get()).await,
            [expected.clone(), expected]
        );
        assert_eq!(HeadlessHost::dispatches(thread), 0);
        drop((tui, hosts));
        let hosting =
            crate::services::provider_hosting::ForcedHosting::non_terminal(provider.as_str());
        if index == 1 {
            host.hold_managed_row(parent);
            HeadlessHost::count_dispatches(parent);
            let input = json!({"prompt":"behind foreign row", "channel_id":parent.to_string(),
            "origin_id":"managed-collision", "source":"wake-watch",
            "metadata":{"routine_id":"foreign-row-routine"}})
            .to_string();
            let queued = post(&app, &uri, &input).await;
            assert_eq!(queued.0, StatusCode::OK, "{}", queued.1);
            assert_eq!(queued.1["status"], "queued");
            assert_eq!(queued, post(&app, &uri, &input).await);
            assert_eq!(
                queue_texts(&host.shared, parent.get()).await,
                ["behind foreign row"]
            );
            host.assert_managed_row_preserved(parent).await;
            assert_eq!(HeadlessHost::dispatches(parent), 0);
            let captured = host.capture_turn(parent, "foreign-routine");
            HeadlessHost::count_dispatches(parent);
            assert!(crate::services::discord::clear_inflight_state(
                &provider,
                parent.get()
            ));
            let kick = || {
                crate::services::discord::queue_io::kick_idle_queue_channel_if_context_available(
                    &host.shared,
                    &provider,
                    parent,
                    "foreign routine row released",
                )
            };
            let (_, (submitted, _)) = tokio::join!(kick(), captured);
            assert!(submitted.contains("foreign-row-routine"), "{submitted}");
            assert!(submitted.contains("behind foreign row"), "{submitted}");
            kick().await;
            assert!(queue_texts(&host.shared, parent.get()).await.is_empty());
            assert_eq!(HeadlessHost::dispatches(parent), 1);
        }
        if index == 0 {
            HeadlessHost::count_dispatches(parent);
            let _parent_active =
                claim_kinded(&host.shared, parent.get(), ActiveTurnKind::UserOrAgent).await;
            let routine = |origin: &str, options: Value| {
                let mut request = json!({
                    "channel_id":parent.to_string(), "prompt":"routine queue check",
                    "source":"wake-watch", "origin_id":origin,
                    "metadata":{"routine_id":"fixture-routine", "event":"fixture-ready"},
                });
                request["metadata"]
                    .as_object_mut()
                    .unwrap()
                    .extend(options.as_object().unwrap().clone());
                request.to_string()
            };
            let tagged = routine("tagged-queued", json!({}));
            let (first, second) =
                tokio::join!(post(&app, &uri, &tagged), post(&app, &uri, &tagged));
            assert_eq!(first.0, StatusCode::OK, "{}", first.1);
            assert_eq!(first.1["status"], "queued");
            assert_eq!(first, second);
            for (origin, options) in [
                ("silent-unavailable", json!({"silent":true})),
                ("delivery-bot-unavailable", json!({"delivery_bot":"notify"})),
            ] {
                let refused = post(&app, &uri, &routine(origin, options)).await;
                assert_eq!(refused.0, StatusCode::SERVICE_UNAVAILABLE, "{}", refused.1);
            }
            test_support::fail_queue_saves(parent, 10);
            let failed = post(&app, &uri, &routine("routine-save-failed", json!({}))).await;
            test_support::queue_save_faults(parent, true);
            assert_eq!(failed.0, StatusCode::SERVICE_UNAVAILABLE, "{}", failed.1);
            let mailbox =
                crate::services::turn_orchestrator::ChannelMailboxRegistry::global_handle(parent)
                    .unwrap();
            let snapshot = mailbox.snapshot().await;
            let mut items = snapshot.intervention_queue.iter();
            let item = items.next().unwrap();
            let context = item.reply_context.as_deref().unwrap();
            assert!(context.contains("source: wake-watch"), "{context}");
            assert!(context.contains("fixture-ready"), "{context}");
            assert!(items.next().is_none());
            assert_eq!(HeadlessHost::dispatches(parent), 0);
            let captured = host.capture_turn(parent, "routine-queued");
            crate::services::discord::health::end_turn(&host.shared, parent.get()).await;
            let kicked =
                crate::services::discord::queue_io::kick_idle_queue_channel_if_context_available(
                    &host.shared,
                    &provider,
                    parent,
                    "routine tagged HTTP regression",
                );
            let (_, (submitted, _)) = tokio::join!(kicked, captured);
            assert!(submitted.contains("fixture-ready"), "{submitted}");
            assert!(submitted.contains("routine queue check"), "{submitted}");

            HeadlessHost::count_dispatches(parent);
            drop(hosting);
            let invalid = json!({"channel_id":parent.to_string(),"prompt":"must not start","new_session":true});
            let (status, answer) = post(&app, &uri, &invalid.to_string()).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{answer}");
            assert_eq!(answer["status"], "clear_unconfirmed");
            assert_eq!(answer["session_cleared"], false);
            assert_eq!(answer["retryable"], true);
            assert_eq!(HeadlessHost::dispatches(parent), 0);
        }
        outbox.abort();
        drop(app);
        host.close().await;
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn owner_channel_external_hold_deliver_is_admitted_pg() {
    use crate::services::discord::health::{register_inject_runtime, test_support};
    use crate::services::turn_orchestrator::QueuePersistenceContext;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 7_896_402;
    crate::db::agents::insert_agent_channels_for_tests(
        &pool,
        "owner-deliver-agent",
        Some(&channel.to_string()),
        None,
    )
    .await;
    let registry = Arc::new(HealthRegistry::new());
    let shared = register_inject_runtime(&registry, &[channel], Some(pool.clone())).await;
    let _gateway = test_support::gateway_ready_for_tests(&shared, &[channel]).await;
    let generation = crate::services::discord::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "1").unwrap();
    let id = poise::serenity_prelude::ChannelId::new(channel);
    crate::services::discord::health::end_turn(&shared, channel).await;
    assert!(
        crate::services::discord::health::queue_texts(&shared, channel)
            .await
            .is_empty()
    );
    let mailbox =
        crate::services::turn_orchestrator::ChannelMailboxRegistry::global_handle(id).unwrap();
    let hashes = registry
        .registered_token_hashes(&ProviderKind::Claude)
        .await;
    assert_eq!(hashes.len(), 1);
    let persistence = QueuePersistenceContext::new(&ProviderKind::Claude, &hashes[0], None);
    mailbox.v2_ensure_channel(&persistence, id).await.unwrap();
    seed_external_turn_row_for_tests(&ProviderKind::Claude, channel);
    let app = router(Some(pool.clone()), Some(registry));
    let input = json!({"text":"지금 턴에 합류해 줘", "author_discord_user_id":"200",
        "source":"imessage", "origin_id":"owner-deliver-origin"});
    let body = input.to_string();
    let first = super::ADMISSION_ENABLED_FOR_TEST
        .scope(true, deliver(&app, "owner-deliver-agent", &body))
        .await;
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
    assert_eq!(first.1["delivery"], "queued", "{}", first.1);
    let replay = super::ADMISSION_ENABLED_FOR_TEST
        .scope(true, deliver(&app, "owner-deliver-agent", &body))
        .await;
    assert_eq!(replay, first);
    let audited: Vec<(String, String, String, Value)> = sqlx::query_as(
        "SELECT entity_type, entity_id, actor, detail FROM audit_logs WHERE action = 'inject'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        audited,
        [(
            "channel".into(),
            channel.to_string(),
            "api:unauthenticated".into(),
            json!({"channel_id": channel.to_string(), "outcome": "queued", "auth_strength": "none"}),
        )],
        "replaying a stored delivery must leave its audit row unchanged",
    );
    let state = mailbox
        .v2_request(|owner| owner.as_ref().unwrap().json())
        .await
        .unwrap();
    assert_eq!(state["items"].as_array().unwrap().len(), 1, "{state}");
    assert_eq!(
        state["admission_receipts"].as_array().unwrap().len(),
        1,
        "{state}"
    );
    let message = state["items"][0]["message_id"].as_u64().unwrap();
    assert_eq!(first.1["turn_id"], format!("discord:{channel}:{message}"));
    let obligation = crate::db::imsg_reply::read_obligation(&pool, "owner-deliver-origin")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        obligation.episode_key,
        Some(format!("turn:claude:{channel}:{message}"))
    );
    assert!(
        state["items"][0]["reply_context"]
            .as_str()
            .unwrap()
            .contains("origin: owner-deliver-origin")
    );
    drop(app);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn origin_retry_audits_the_already_delivered_input_once_pg() {
    assert_origin_retry_audits_once(false).await;
}

#[tokio::test(flavor = "current_thread")]
async fn origin_retry_recovers_an_audit_when_staging_failed_pg() {
    assert_origin_retry_audits_once(true).await;
}

async fn assert_origin_retry_audits_once(staging_failed: bool) {
    use std::sync::atomic::Ordering;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 7_896_403;
    let agent = "audit-retry-agent";
    let origin = "audit-retry-origin";
    crate::db::agents::insert_agent_channels_for_tests(
        &pool,
        agent,
        Some(&channel.to_string()),
        None,
    )
    .await;
    let registry = Arc::new(HealthRegistry::new());
    register_bot_auth_for_tests(&registry, "claude", channel, Some(100), vec![200], false).await;
    seed_external_turn_row_for_tests(&ProviderKind::Claude, channel);
    let app = router(Some(pool.clone()), Some(registry));
    let body = json!({
        "text": "deliver once", "author_discord_user_id": "200",
        "source": "imessage", "origin_id": origin,
    })
    .to_string();
    let probe = super::DeliveryProbe::default();
    let send = || {
        super::DELIVERY_PROBE_FOR_TEST.scope(
            probe.clone(),
            super::ADMISSION_ENABLED_FOR_TEST.scope(false, deliver(&app, agent, &body)),
        )
    };
    let (reject, restore) = if staging_failed {
        (
            "CREATE FUNCTION reject_audit_staging() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN RAISE EXCEPTION 'staging unavailable' USING ERRCODE = '40001'; END; $$;
             CREATE TRIGGER reject_audit_staging BEFORE UPDATE ON imsg_reply_obligations
             FOR EACH ROW WHEN (OLD.admission_result IS NULL AND NEW.admission_result ? 'pending_audit')
             EXECUTE FUNCTION reject_audit_staging();",
            "DROP TRIGGER reject_audit_staging ON imsg_reply_obligations",
        )
    } else {
        (
            "ALTER TABLE audit_logs ADD CONSTRAINT reject_inject_audit CHECK (action <> 'inject')",
            "ALTER TABLE audit_logs DROP CONSTRAINT reject_inject_audit",
        )
    };
    sqlx::raw_sql(reject).execute(&pool).await.unwrap();
    let (status, response) = send().await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{response}");
    assert_eq!(response["error"], "admission_settlement_failed");
    let count_audits = || {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM audit_logs WHERE action = 'inject'")
            .fetch_one(&pool)
    };
    assert_eq!(count_audits().await.unwrap(), 0);
    assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
    let pending = crate::db::imsg_reply::read_obligation(&pool, origin)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.admission, "admitting");
    assert_eq!(pending.admission_result.is_none(), staging_failed);
    sqlx::query(restore).execute(&pool).await.unwrap();

    let retry = if staging_failed {
        super::tests::retry_across_nodes(&_root, &pool, &pending, &probe, send, count_audits).await
    } else {
        let (retry, concurrent_retry) = tokio::join!(send(), send());
        assert_eq!(concurrent_retry, retry);
        retry
    };
    assert_eq!(retry.0, StatusCode::OK, "{}", retry.1);
    assert_eq!(retry.1["delivery"], "queued");
    assert_eq!(send().await, retry);
    assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
    assert_eq!(count_audits().await.unwrap(), 1);
    drop(app);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn different_origin_ids_accept_equal_text_inside_the_dedup_window_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 7_896_401;
    crate::db::agents::insert_agent_channels_for_tests(
        &pool,
        "equal-origin-agent",
        Some(&channel.to_string()),
        None,
    )
    .await;
    let registry = Arc::new(HealthRegistry::new());
    register_bot_auth_for_tests(&registry, "claude", channel, Some(100), vec![200], false).await;
    seed_external_turn_row_for_tests(&ProviderKind::Claude, channel);
    let app = router(Some(pool.clone()), Some(registry));
    let mut turns = Vec::new();
    for origin in ["equal-origin-first", "equal-origin-second"] {
        let input = json!({"text":"한 번 더 확인해 줘", "author_discord_user_id":"200",
            "source":"imessage", "origin_id":origin});
        let (status, body) = deliver(&app, "equal-origin-agent", &input.to_string()).await;
        assert_eq!(status, StatusCode::OK, "{origin}: {body}");
        assert_eq!(body["delivery"], "queued", "{origin}: {body}");
        turns.push(body["turn_id"].clone());
    }
    assert_ne!(turns[0], turns[1]);
    let handle = crate::services::turn_orchestrator::ChannelMailboxRegistry::global_handle(
        poise::serenity_prelude::ChannelId::new(channel),
    )
    .unwrap();
    let queue = handle.snapshot().await.intervention_queue;
    assert_eq!(queue.len(), 2);
    let origins: Vec<_> = queue
        .iter()
        .map(|item| {
            item.source_message_queued_generations[0]
                .origin_id
                .as_deref()
        })
        .collect();
    assert_eq!(
        origins,
        [Some("equal-origin-first"), Some("equal-origin-second")]
    );
    let without_origin = json!({"text":"한 번 더 확인해 줘", "author_discord_user_id":"200"});
    let (status, body) = deliver(&app, "equal-origin-agent", &without_origin.to_string()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["detail"], "LastItemDedup", "{body}");
    drop(app);
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn an_external_tui_turn_row_is_busy_for_start_and_deliver_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let cc = 6_245_111_u64;
    crate::db::agents::insert_agent_channels_for_tests(
        &pool,
        "busy-agent",
        Some(&cc.to_string()),
        None,
    )
    .await;
    let registry = Arc::new(HealthRegistry::new());
    use crate::services::discord::health::{register_inject_runtime, test_support};
    let shared = register_inject_runtime(&registry, &[cc], Some(pool.clone())).await;
    let _gateway = test_support::gateway_ready_for_tests(&shared, &[cc]).await;
    // The TUI-direct turn holds only its durable row; the mailbox stays free.
    seed_external_turn_row_for_tests(&ProviderKind::Claude, cc);
    let app = router(Some(pool), Some(registry));

    let start = json!({"prompt": "first status?"}).to_string();
    let input = json!({"text": "status?", "author_discord_user_id": "200"}).to_string();
    let (start_status, started) = post(&app, "/agents/busy-agent/turn/start", &start).await;
    let (deliver_status, delivered) = deliver(&app, "busy-agent", &input).await;
    let shape = |status: StatusCode, body: &Value, key: &str| {
        let field = |name: &str| body[name].as_str().unwrap_or("-").to_string();
        format!("{} {} {}", status.as_u16(), field(key), field("reason"))
    };
    let observed = [
        shape(start_status, &started, "status"),
        shape(deliver_status, &delivered, "delivery"),
    ];
    assert_eq!(
        observed,
        ["200 queued -", "200 queued external_turn_active"],
        "{started} {delivered}"
    );
}

/// A reply queued behind a TUI-direct turn is, as the live enqueue normalized it, a singleton the
/// queued-head claim reserves durably.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_reply_queued_behind_a_busy_turn_is_a_claimable_singleton_pg() {
    use crate::services::turn_orchestrator::{
        ChannelMailboxRegistry, QueueIdentity, QueuePersistenceContext, QueuedHeadClaim,
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let cc = 6_813_001_u64;
    let seed = crate::db::agents::insert_agent_channels_for_tests;
    seed(&pool, "head-agent", Some(&cc.to_string()), None).await;
    let registry = Arc::new(HealthRegistry::new());
    use crate::services::discord::health::{register_inject_runtime, test_support};
    let shared = register_inject_runtime(&registry, &[cc], Some(pool.clone())).await;
    let _gateway = test_support::gateway_ready_for_tests(&shared, &[cc]).await;
    seed_external_turn_row_for_tests(&ProviderKind::Claude, cc);
    let app = router(Some(pool), Some(registry));

    let start = json!({"prompt": "first status?"}).to_string();
    let input = json!({"text": "status?", "author_discord_user_id": "200"}).to_string();
    let (start_status, started) = post(&app, "/agents/head-agent/turn/start", &start).await;
    let (_, delivered) = deliver(&app, "head-agent", &input).await;
    assert_eq!(start_status, StatusCode::OK, "{started}");
    assert_eq!(started["status"], "queued");
    assert_eq!(delivered["delivery"], "queued", "{delivered}");

    let channel = poise::serenity_prelude::ChannelId::new(cc);
    let handle = ChannelMailboxRegistry::global_handle(channel).expect("intake mailbox");
    let mut queue = handle.snapshot().await.intervention_queue;
    assert_eq!(queue.len(), 2);
    for (item, result) in queue.iter().zip([started, delivered]) {
        assert_eq!(item.source_message_ids, [item.message_id]);
        assert_eq!(
            result["turn_id"],
            format!("discord:{cc}:{}", item.message_id)
        );
    }
    let head = queue.remove(0);
    let persistence =
        QueuePersistenceContext::new(&ProviderKind::Claude, shared.queue_fixture_parts().1, None);
    let claim = handle
        .claim_queued_head(QueueIdentity::of(&head), persistence)
        .await;
    assert!(matches!(claim, QueuedHeadClaim::Reserved(_)));
}

/// The route reaches a scripted pane only when switched on; a pane veto hands the input back to
/// the queue front and names itself.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn the_route_injects_into_a_busy_tui_direct_turn_only_when_switched_on_pg() {
    super::tests::assert_busy_tui_delivery_audit().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn the_route_appends_once_to_an_attached_composer_pg() {
    use crate::services::discord::health::{InjectPane, queue_texts, register_inject_runtime};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let agents = [("attached-composer", 6_845_612)];
    for (agent, channel) in agents {
        crate::db::agents::insert_agent_channels_for_tests(
            &pool,
            agent,
            Some(&channel.to_string()),
            None,
        )
        .await;
    }
    let registry = Arc::new(HealthRegistry::new());
    let shared = register_inject_runtime(
        &registry,
        &agents.map(|(_, channel)| channel),
        Some(pool.clone()),
    )
    .await;
    let draft = "  사람 초안 첫 줄\n\n  둘째 줄 — 그대로 보존";
    let mut outside = InjectPane::new(agents[0].1, "external");
    outside.bind_hosted(&pool, &shared.token_hash).await;
    outside.set("composer", draft);
    let app = router(Some(pool), Some(registry));
    let input = json!({
        "text": "status?", "author_discord_user_id": "200",
        "source": "imessage", "origin_id": "attached-http",
    })
    .to_string();
    let (status, body) = deliver(&app, agents[0].0, &input).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["delivery"], "unconfirmed", "{body}");
    assert_eq!(body["reason"], "inject_unconfirmed", "{body}");
    assert_eq!(body["detail"], "contaminated_submit", "{body}");
    assert!(queue_texts(&shared, agents[0].1).await.is_empty());
    assert_eq!(outside.keys(), ["paste-buffer", "send-keys"]);
    assert_eq!(outside.tmux_calls(), 0);
    let records = outside.records();
    assert_eq!(records.len(), 1);
    let buffer = outside.read("buffer").unwrap();
    assert_eq!(buffer.matches("status?").count(), 1);
    assert_eq!(records[0], format!("{draft}{buffer}"));
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn turn_start_rejects_dm_user_id_without_starting_in_the_channel_pg() {
    use crate::services::discord::health::{
        inflight_rows_for_tests, queue_texts, register_inject_runtime,
    };

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 6_845_304_u64;
    crate::db::agents::insert_agent_channels_for_tests(
        &pool,
        "dm-start-agent",
        Some(&channel.to_string()),
        None,
    )
    .await;
    let registry = Arc::new(HealthRegistry::new());
    let shared = register_inject_runtime(&registry, &[channel], Some(pool.clone())).await;
    let app = router(Some(pool.clone()), Some(registry));
    let start = json!({"prompt": "status?", "dm_user_id": "100000000000000001"}).to_string();
    let (status, body) = post(&app, "/agents/dm-start-agent/turn/start", &start).await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        inflight_rows_for_tests(&ProviderKind::Claude, &[channel]),
        0
    );
    assert!(queue_texts(&shared, channel).await.is_empty());

    drop(app);
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_turn_mode_direct_turn_queues_deliver_and_start_pg() {
    use crate::services::discord::health::{
        inflight_rows_for_tests, queue_texts, seed_presence_for_tests,
        set_human_input_auth_for_tests, settled_reason, test_support,
    };
    use adk_discord::services::discord::turn_presence::activity::unbound::live::fixture_tests::Rig;

    let user = r#"{"type":"user","uuid":"a","message":{"content":"direct"}}"#;
    let agents = [
        ("tm-busy", 6_845_301_u64, format!("{user}\n"), "open"),
        (
            "tm-unknown",
            6_845_302,
            format!("{user}\n{{\"type\":\"user\"\n"),
            "facts_halted",
        ),
        (
            "tm-missing",
            6_845_303,
            String::new(),
            "session_identity_unresolved",
        ),
    ];
    let input = json!({"text": "status?", "author_discord_user_id": "200"}).to_string();
    let start = json!({"prompt": "next status?"}).to_string();
    let mut observed = Vec::new();
    let mut presence = Vec::new();
    for (index, (agent, channel, transcript, reason)) in agents.iter().enumerate() {
        let provider = ProviderKind::Claude;
        let make = crate::services::discord::make_shared_data_for_tests_with_storage;
        let rig = Rig::new_on(make, *channel, true, false).await;
        let shared = rig.shared.clone();
        let pool = rig.pool().clone();
        let seed = crate::db::agents::insert_agent_channels_for_tests;
        seed(&pool, agent, Some(&channel.to_string()), None).await;
        let registry = Arc::new(HealthRegistry::new());
        set_human_input_auth_for_tests(&shared, Some(100), vec![200], false).await;
        shared.settings.write().await.allowed_channel_ids = vec![*channel];
        registry.register("claude".into(), shared.clone()).await;
        let _gateway = test_support::gateway_ready_for_tests(&shared, &[*channel]).await;
        let path = rig.root.path().join("parent.jsonl");
        std::fs::write(&path, transcript).unwrap();
        let confirmation = rig.bind_transcript(&provider, &path).await;
        if transcript.is_empty() {
            std::fs::rename(&path, path.with_extension("moved")).unwrap();
        }
        assert_eq!(settled_reason(&shared, &provider, *channel).await, *reason);
        let rows = || inflight_rows_for_tests(&provider, &[*channel]);
        assert_eq!(rows(), 0);
        let app = router(Some(pool), Some(registry));
        let (status, body) = deliver(&app, agent, &input).await;
        let field = |body: &Value, name: &str| body[name].as_str().unwrap_or("-").to_string();
        let queued = queue_texts(&shared, *channel).await.len();
        let (start_status, started) =
            post(&app, &format!("/agents/{agent}/turn/start"), &start).await;
        assert_eq!(
            queue_texts(&shared, *channel).await,
            ["status?", "next status?"],
            "{started}"
        );
        observed.push(format!(
            "{agent}: deliver {} {} {} queued={queued} start {} {}",
            status.as_u16(),
            field(&body, "delivery"),
            field(&body, "reason"),
            start_status.as_u16(),
            field(&started, "status"),
        ));
        assert_eq!(rows(), 0, "a held deliver or start writes no row");
        seed_presence_for_tests(*channel, index == 0);
        let confirmation = if index == 2 {
            drop(confirmation);
            None
        } else {
            Some(confirmation)
        };
        let (status, body) = get(&app, &format!("/agents/{agent}/turn")).await;
        presence.push((status.as_u16(), body["turn_presence"]["activity"].clone()));
        drop(confirmation);
        drop(app);
        rig.close().await;
    }
    assert_eq!(
        observed,
        [
            "tm-busy: deliver 200 queued external_turn_active queued=1 start 200 queued",
            "tm-unknown: deliver 200 queued turn_activity_unknown queued=1 start 200 queued",
            "tm-missing: deliver 200 queued turn_activity_unknown queued=1 start 200 queued",
        ]
    );
    let expected = [
        (200, json!("busy")),
        (200, json!("unknown")),
        (200, Value::Null),
    ];
    assert_eq!(presence, expected);
}

#[tokio::test(flavor = "current_thread")]
async fn target_and_author_gates_run_at_the_route_boundary_pg() {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let (cc, cdx) = (6_245_101_u64, 6_245_102_u64);
    let (cc_id, cdx_id) = (cc.to_string(), cdx.to_string());
    let seed = crate::db::agents::insert_agent_channels_for_tests;
    seed(&pool, "deliver-agent", Some(&cc_id), Some(&cdx_id)).await;
    seed(&pool, "unbound-agent", None, None).await;
    let registry = Arc::new(HealthRegistry::new());
    register_bot_auth_for_tests(&registry, "claude", cc, Some(100), vec![200], false).await;
    // A second bot that opens itself to everyone must not widen who may inject.
    register_bot_auth_for_tests(&registry, "codex", cdx, None, vec![200], true).await;
    let app = router(Some(pool.clone()), Some(registry));
    let with = |extra: Value| {
        let mut payload = json!({"text": "status?", "author_discord_user_id": "200"});
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        payload.to_string()
    };
    #[rustfmt::skip]
    let cases = [
        ("missing-agent", with(json!({})), StatusCode::NOT_FOUND, "agent not found"),
        ("unbound-agent", with(json!({})), StatusCode::CONFLICT, "agent primary provider is not configured"),
        ("deliver-agent", with(json!({"channel_id": "999"})), StatusCode::SERVICE_UNAVAILABLE, "thread_parent_unverified"),
        ("deliver-agent", with(json!({"provider": "nope"})), StatusCode::BAD_REQUEST, "unsupported provider override: nope"),
        ("deliver-agent", with(json!({"author_discord_user_id": "300"})), StatusCode::FORBIDDEN, "author_not_allowed"),
        ("deliver-agent", with(json!({"provider": "codex"})), StatusCode::FORBIDDEN, "author_not_allowed"),
        ("deliver-agent", with(json!({})), StatusCode::SERVICE_UNAVAILABLE, "runtime_unavailable"),
    ];
    for (agent, payload, status, error) in cases {
        let (actual, response) = deliver(&app, agent, &payload).await;
        assert_eq!(
            (
                actual,
                response["error"]
                    .as_str()
                    .or_else(|| response["status"].as_str())
            ),
            (status, Some(error)),
            "{agent} {payload}"
        );
    }
    let audited: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_logs WHERE action = 'inject'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(audited, 0, "rejected requests must leave no delivery audit");
    drop(app);
    pool.close().await;
    pg_db.drop().await;
}

#[cfg(unix)]
mod s1a {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use axum::Router;
    use axum::http::StatusCode;
    use serde_json::{Value, json};
    use sqlx::PgPool;
    use tokio::sync::{Barrier, Notify, mpsc};
    use tokio::task::JoinHandle;

    use super::super::DeliveryProbe;
    use super::super::tests::deliver_with_probe;
    use super::{Arc, TestPostgresDb, router};
    use crate::db::imsg_reply::{Obligation, read_obligation};
    use crate::services::discord::SharedData;
    use crate::services::discord::health::{
        HealthRegistry, InjectPane, inject_hook, queue_texts, register_inject_runtime,
        seed_external_turn_row_for_tests, set_human_input_auth_for_tests, test_support,
    };
    use crate::services::provider::ProviderKind;

    type Answer = (StatusCode, Value);

    struct Fixture {
        db: TestPostgresDb,
        pool: PgPool,
        peer: PgPool,
        app: Router,
        peer_app: Router,
        shared: Arc<SharedData>,
        channel: u64,
        calls: Arc<AtomicUsize>,
        _root: crate::config::TestRuntimeRootGuard,
    }

    impl Fixture {
        async fn create(channel: u64) -> Self {
            let root = crate::config::TestRuntimeRootGuard::new();
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            let peer = db.connect_and_migrate().await;
            let tables: (bool, bool) = sqlx::query_as(
                "SELECT to_regclass('imsg_reply_obligations') IS NOT NULL,
                        to_regclass('imsg_reply_actions') IS NOT NULL",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(tables, (true, true), "the real S0 migration must execute");
            crate::db::agents::insert_agent_channels_for_tests(
                &pool,
                "s1a-agent",
                Some(&channel.to_string()),
                None,
            )
            .await;
            let registry = Arc::new(HealthRegistry::new());
            let shared =
                register_inject_runtime(&registry, &[channel, channel + 100], Some(pool.clone()))
                    .await;
            let app = router(Some(pool.clone()), Some(registry.clone()));
            let peer_app = router(Some(peer.clone()), Some(registry));
            Self {
                db,
                pool,
                peer,
                app,
                peer_app,
                shared,
                channel,
                calls: Arc::new(AtomicUsize::new(0)),
                _root: root,
            }
        }

        fn probe(&self) -> DeliveryProbe {
            DeliveryProbe {
                calls: self.calls.clone(),
                ..Default::default()
            }
        }

        fn busy(&self) {
            seed_external_turn_row_for_tests(&ProviderKind::Claude, self.channel);
        }

        async fn pane(&self) -> InjectPane {
            InjectPane::hosted(
                self.channel,
                "external",
                &self.pool,
                &self.shared.token_hash,
            )
            .await
        }

        async fn call(&self, enabled: bool, body: Value) -> Answer {
            deliver_with_probe(&self.app, "s1a-agent", enabled, self.probe(), &body).await
        }

        async fn row(&self, origin: &str) -> Obligation {
            read_obligation(&self.peer, origin).await.unwrap().unwrap()
        }

        async fn counts(&self) -> (i64, i64) {
            sqlx::query_as(
                "SELECT (SELECT COUNT(*) FROM imsg_reply_obligations),
                        (SELECT COUNT(*) FROM imsg_reply_actions)",
            )
            .fetch_one(&self.peer)
            .await
            .unwrap()
        }

        fn assert_calls(&self, count: usize) {
            assert_eq!(
                self.calls.load(Ordering::SeqCst),
                count,
                "actual delivery polls"
            );
        }

        async fn close(self) {
            drop(self.app);
            drop(self.peer_app);
            self.pool.close().await;
            self.peer.close().await;
            self.db.drop().await;
        }
    }

    fn input(origin: Option<&str>, text: &str, author: u64) -> Value {
        json!({
            "text": text, "author_discord_user_id": author.to_string(),
            "source": "imessage", "origin_id": origin,
        })
    }

    async fn parked(f: &Fixture, origin: &str) -> (JoinHandle<Answer>, Arc<Notify>) {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let probe = DeliveryProbe {
            calls: f.calls.clone(),
            entered: Some(entered.clone()),
            release: Some(release.clone()),
        };
        let (app, body) = (f.app.clone(), input(Some(origin), "status?", 200));
        let task =
            tokio::spawn(
                async move { deliver_with_probe(&app, "s1a-agent", true, probe, &body).await },
            );
        tokio::time::timeout(Duration::from_secs(10), entered.notified())
            .await
            .expect("authorized admission must reach the parked delivery");
        assert_eq!(f.row(origin).await.admission, "admitting");
        (task, release)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn s1a_author_before_origin_insert() {
        let f = Fixture::create(8_624_502).await;
        f.busy();
        let denied = f
            .call(true, input(Some("denied-author"), "status?", 300))
            .await;
        assert_eq!(
            denied,
            (
                StatusCode::FORBIDDEN,
                json!({"ok": false, "error": "author_not_allowed"})
            )
        );
        assert_eq!(
            f.counts().await,
            (0, 0),
            "authorization must precede INSERT"
        );
        f.assert_calls(0);
        set_human_input_auth_for_tests(&f.shared, None, vec![200], true).await;
        assert_eq!(
            f.call(true, input(Some("ownerless"), "status?", 200))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(f.counts().await, (0, 0));
        set_human_input_auth_for_tests(&f.shared, Some(100), vec![200], true).await;
        let allowed = f
            .call(true, input(Some("allowed-author"), "status?", 200))
            .await;
        assert_eq!(allowed.0, StatusCode::OK, "{}", allowed.1);
        assert_eq!(
            f.counts().await,
            (1, 0),
            "same ON route must insert for an allowed author"
        );
        assert_eq!(queue_texts(&f.shared, f.channel).await, ["status?"]);
        f.assert_calls(1);
        f.close().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn s1a_origin_required_and_collision() {
        let f = Fixture::create(8_624_503).await;
        f.busy();
        for origin in [None, Some(""), Some("   ")] {
            let response = f.call(true, input(origin, "status?", 200)).await;
            assert_eq!(
                response.0,
                StatusCode::BAD_REQUEST,
                "missing GUID: {}",
                response.1
            );
        }
        let long = "g".repeat(257);
        assert_eq!(
            f.call(true, input(Some(&long), "status?", 200)).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(f.counts().await, (0, 0));
        f.assert_calls(0);
        let original = f
            .call(true, input(Some("MiXeD-GUID"), "  status?\n", 200))
            .await;
        assert_eq!(original.0, StatusCode::OK, "{}", original.1);
        let mut normalized = input(Some("MiXeD-GUID"), "status?", 200);
        normalized["source"] = json!(" imessage ");
        assert_eq!(
            f.call(true, normalized).await,
            original,
            "actual trimmed delivery bytes determine the hash"
        );
        let conflict = f
            .call(true, input(Some("MiXeD-GUID"), "different text", 200))
            .await;
        assert_eq!(conflict.0, StatusCode::CONFLICT, "{}", conflict.1);
        assert_eq!(conflict.1["error"], "origin_conflict");
        f.assert_calls(1);
        let different_case = f
            .call(true, input(Some("mixed-guid"), "case distinct", 200))
            .await;
        assert_eq!(different_case.0, StatusCode::OK, "{}", different_case.1);
        assert_eq!(f.row("MiXeD-GUID").await.origin_id, "MiXeD-GUID");
        assert_eq!(f.counts().await, (2, 0));
        f.assert_calls(2);
        f.close().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn s1a_same_guid_concurrent_single_effect() {
        let f = Fixture::create(8_624_504).await;
        f.busy();
        let barrier = Arc::new(Barrier::new(3));
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let (tx, mut rx) = mpsc::channel(2);
        let mut tasks = Vec::new();
        for app in [f.app.clone(), f.peer_app.clone()] {
            let (barrier, tx) = (barrier.clone(), tx.clone());
            let probe = DeliveryProbe {
                calls: f.calls.clone(),
                entered: Some(entered.clone()),
                release: Some(release.clone()),
            };
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                let answer = deliver_with_probe(
                    &app,
                    "s1a-agent",
                    true,
                    probe,
                    &input(Some("concurrent"), "status?", 200),
                )
                .await;
                tx.send(answer).await.unwrap();
            }));
        }
        drop(tx);
        barrier.wait().await;
        tokio::time::timeout(Duration::from_secs(10), entered.notified())
            .await
            .expect("one INSERT owner enters delivery");
        let pending = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await;
        let calls = f.calls.load(Ordering::SeqCst);
        release.notify_waiters();
        assert_eq!(calls, 1, "ON CONFLICT loser must not poll delivery");
        let pending = pending
            .expect("duplicate returns while delivery is parked")
            .unwrap();
        assert_eq!(pending.0, StatusCode::ACCEPTED, "{}", pending.1);
        assert_eq!(pending.1["error"], "admission_pending");
        let accepted = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .unwrap()
            .unwrap();
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(accepted.0, StatusCode::OK, "{}", accepted.1);
        assert_eq!(
            f.call(true, input(Some("concurrent"), "status?", 200))
                .await,
            accepted
        );
        assert_eq!(f.counts().await, (1, 0));
        assert_eq!(queue_texts(&f.shared, f.channel).await, ["status?"]);
        f.assert_calls(1);
        f.close().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn s1a_admitting_retry_never_redelivers() {
        let f = Fixture::create(8_624_505).await;
        f.busy();
        let (task, release) = parked(&f, "retry-pending").await;
        let retry = deliver_with_probe(
            &f.peer_app,
            "s1a-agent",
            true,
            f.probe(),
            &input(Some("retry-pending"), "status?", 200),
        )
        .await;
        release.notify_one();
        let accepted = task.await.unwrap();
        assert_eq!(retry.0, StatusCode::ACCEPTED, "{}", retry.1);
        assert_eq!(retry.1["error"], "admission_pending");
        assert_eq!(accepted.0, StatusCode::OK, "{}", accepted.1);
        assert_eq!(queue_texts(&f.shared, f.channel).await, ["status?"]);
        f.assert_calls(1);
        f.close().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn s1a_refusal_requires_no_effect_proof() {
        let f = Fixture::create(8_624_507).await;
        let known = input(Some("known-refusal"), "status?", 200);
        let (task, release) = parked(&f, "known-refusal").await;
        set_human_input_auth_for_tests(&f.shared, Some(100), Vec::new(), false).await;
        release.notify_one();
        let refused = task.await.unwrap();
        assert_eq!(refused.0, StatusCode::FORBIDDEN, "{}", refused.1);
        let row = f.row("known-refusal").await;
        assert_eq!(
            (row.admission.as_str(), row.resolution.as_str()),
            ("refused", "closed")
        );
        assert!(row.closed_at.is_some());
        assert!(queue_texts(&f.shared, f.channel).await.is_empty());
        set_human_input_auth_for_tests(&f.shared, Some(100), vec![200], false).await;
        assert_eq!(f.call(true, known).await, refused);
        f.assert_calls(1);

        let pane = f.pane().await;
        let _composer = pane.hold_composer();
        inject_hook::fault_handback(f.channel, inject_hook::HandbackFault::AnswerLost);
        let uncertain = input(
            Some("uncertain-refusal"),
            "effect persisted but answer lost",
            200,
        );
        let response = f.call(true, uncertain.clone()).await;
        assert_eq!(
            response.0,
            StatusCode::SERVICE_UNAVAILABLE,
            "{}",
            response.1
        );
        assert_eq!(response.1["error"], "queue_refused");
        assert_eq!(
            queue_texts(&f.shared, f.channel).await,
            ["effect persisted but answer lost"]
        );
        let row = f.row("uncertain-refusal").await;
        assert_eq!(
            (row.admission.as_str(), row.resolution.as_str()),
            ("unknown", "open"),
            "a settled effect uncertainty is unknown, not proved refusal"
        );
        assert!(row.closed_at.is_none());
        let retry = f.call(true, uncertain).await;
        assert_eq!(retry.0, StatusCode::ACCEPTED, "{}", retry.1);
        assert_eq!(retry.1["error"], "admission_unknown");
        assert_eq!(
            queue_texts(&f.shared, f.channel).await,
            ["effect persisted but answer lost"],
            "the unknown retry adds no second effect"
        );
        f.assert_calls(2);
        assert_eq!(f.counts().await, (2, 0));
        drop(pane);
        f.close().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn s1a_pg_failure_no_effect() {
        let f = Fixture::create(8_624_508).await;
        f.busy();
        assert_eq!(
            f.call(true, input(Some("insert-positive"), "positive", 200))
                .await
                .0,
            StatusCode::OK
        );
        // Reject only INSERT so the live authorized route proves storage failure precedes delivery.
        sqlx::raw_sql("CREATE FUNCTION s1a_fail_insert() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 's1a INSERT fault'; END $$; CREATE TRIGGER s1a_insert_fault BEFORE INSERT ON imsg_reply_obligations FOR EACH ROW EXECUTE FUNCTION s1a_fail_insert()")
            .execute(&f.pool).await.unwrap();
        let failed = f
            .call(true, input(Some("insert-failure"), "must not deliver", 200))
            .await;
        assert_eq!(failed.0, StatusCode::SERVICE_UNAVAILABLE, "{}", failed.1);
        assert!(
            read_obligation(&f.peer, "insert-failure")
                .await
                .unwrap()
                .is_none()
        );
        f.assert_calls(1);
        assert_eq!(queue_texts(&f.shared, f.channel).await, ["positive"]);
        assert_eq!(f.counts().await, (1, 0));
        f.close().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn s1a_settlement_failure_keeps_admitting_without_success_or_redelivery() {
        let f = Fixture::create(8_624_514).await;
        f.busy();
        // Reject only the settlement UPDATE: delivery binds and occurs once, while failed settlement
        // cannot invent success.
        sqlx::raw_sql("CREATE FUNCTION s1a_fail_settlement() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 's1a settlement fault'; END $$; CREATE TRIGGER s1a_settlement_fault BEFORE UPDATE ON imsg_reply_obligations FOR EACH ROW WHEN (NEW.admission IS DISTINCT FROM OLD.admission) EXECUTE FUNCTION s1a_fail_settlement()")
            .execute(&f.pool).await.unwrap();
        let body = input(Some("settlement-failure"), "delivered once", 200);
        let response = f.call(true, body.clone()).await;
        assert_eq!(
            response.0,
            StatusCode::SERVICE_UNAVAILABLE,
            "{}",
            response.1
        );
        assert_eq!(f.row("settlement-failure").await.admission, "admitting");
        assert_eq!(queue_texts(&f.shared, f.channel).await, ["delivered once"]);
        let retry = f.call(true, body).await;
        assert_eq!(retry.0, StatusCode::ACCEPTED, "{}", retry.1);
        assert_eq!(retry.1["error"], "admission_pending");
        f.assert_calls(1);
        assert_eq!(f.counts().await, (1, 0));
        f.close().await;
    }

    /// S1b: each delivery binds the admitted GUID before its own effect and carries the contract.
    mod s1b {
        use poise::serenity_prelude::ChannelId;

        use super::*;
        use crate::services::discord::health::{end_turn, start_without_gateway};
        use crate::services::imsg_reply::ReplyObligation;
        use crate::services::turn_orchestrator::Intervention;

        fn contract(f: &Fixture, origin: &str) -> String {
            ReplyObligation::new(f.pool.clone(), origin).contract()
        }

        async fn queue(f: &Fixture) -> Vec<Intervention> {
            let mailboxes = f.shared.queue_fixture_parts().0;
            let channel = ChannelId::new(f.channel);
            mailboxes
                .handle(channel)
                .snapshot()
                .await
                .intervention_queue
        }

        async fn clear_fault(f: &Fixture) {
            let drop = sqlx::raw_sql("DROP TRIGGER s1b_fault ON imsg_reply_obligations");
            drop.execute(&f.pool).await.unwrap();
        }

        /// Records the end of `episode` the way the terminal observer will: by its exact key.
        async fn episode_ended(f: &Fixture, episode: &str) -> u64 {
            sqlx::query(
                "UPDATE imsg_reply_obligations SET terminal_seen_at = NOW()
                 WHERE episode_key = $1 AND resolution = 'open'",
            )
            .bind(episode)
            .execute(&f.peer)
            .await
            .unwrap()
            .rows_affected()
        }

        #[tokio::test(flavor = "current_thread")]
        async fn p1_2_c_queue_restart_contract_roundtrip() {
            let f = Fixture::create(8_624_523).await;
            f.busy();
            let guid = "p:0/RESTART";
            let answer = f.call(true, input(Some(guid), "after restart", 200)).await;
            assert_eq!(answer.1["delivery"], "queued", "{}", answer.1);
            let token_hash = f.shared.queue_fixture_parts().1.to_string();
            let load = crate::services::turn_orchestrator::load_pending_queues;
            let (restored, _) = load(&ProviderKind::Claude, &token_hash);
            let restored = &restored[&ChannelId::new(f.channel)];
            let seen: Vec<_> = restored
                .iter()
                .map(|item| (item.text.as_str(), item.reply_context.clone()))
                .collect();
            assert_eq!(seen, [("after restart", Some(contract(&f, guid)))]);
            let queued_id = f.row(guid).await.queued_message_id;
            assert_eq!(queued_id, Some(restored[0].message_id.get().to_string()));
            f.close().await;
        }

        #[tokio::test(flavor = "current_thread")]
        async fn p1_2_e_binding_failure_zero_pane_effect() {
            let f = Fixture::create(8_624_524).await;
            let pane = f.pane().await;
            sqlx::raw_sql("CREATE FUNCTION s1b_fault() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 's1b fault'; END $$; CREATE TRIGGER s1b_fault BEFORE UPDATE ON imsg_reply_obligations FOR EACH ROW WHEN (NEW.episode_key IS NOT NULL AND OLD.episode_key IS NULL) EXECUTE FUNCTION s1b_fault()")
                .execute(&f.pool)
                .await
                .unwrap();
            let failed = f
                .call(true, input(Some("bind-fault"), "status?", 200))
                .await;
            assert_eq!(failed.0, StatusCode::SERVICE_UNAVAILABLE, "{}", failed.1);
            assert_eq!(
                (&failed.1["error"], &failed.1["detail"]),
                (&json!("queue_refused"), &json!("reply_unbound"))
            );
            assert!(
                pane.keys().is_empty(),
                "no paste or Enter without a binding"
            );
            assert!(
                pane.read("buffer").is_none(),
                "nothing was loaded for the pane"
            );
            assert!(queue_texts(&f.shared, f.channel).await.is_empty());
            let row = f.row("bind-fault").await;
            assert_eq!(
                (row.admission.as_str(), row.resolution.as_str()),
                ("unknown", "open")
            );
            assert_eq!((row.episode_key, row.inject_nonce), (None, None));
            clear_fault(&f).await;
            // The unbound owner's reservation is gone, so the next admitted input reaches the pane.
            let next = f
                .call(true, input(Some("bind-after"), "status?", 200))
                .await;
            assert_eq!(next.1["delivery"], "injected", "{}", next.1);
            drop(pane);
            f.close().await;
        }

        #[tokio::test(flavor = "current_thread")]
        async fn s1b_started_identity_before_provider_effect() {
            let f = Fixture::create(8_624_526).await;
            let _starts = start_without_gateway(f.channel);
            let guid = "p:0/START";
            let answer = f.call(true, input(Some(guid), "status?", 200)).await;
            assert_eq!(answer.1["delivery"], "started", "{}", answer.1);
            let turn = answer.1["turn_id"].as_str().unwrap();
            let message = turn.rsplit(':').next().unwrap();
            let episode = format!("turn:claude:{}:{message}", f.channel);
            let seen = inject_hook::StartSeen {
                episode: Some(episode.clone()),
                contract: Some(contract(&f, guid)),
            };
            assert_eq!(
                inject_hook::starts_seen(f.channel),
                std::slice::from_ref(&seen)
            );
            assert_eq!(f.row(guid).await.episode_key, Some(episode));
            end_turn(&f.shared, f.channel).await;
            let _gateway = test_support::gateway_ready_for_tests(&f.shared, &[f.channel]).await;
            let off = f
                .call(false, input(Some("p:0/START-OFF"), "status?", 200))
                .await;
            assert_eq!(off.1["delivery"], "started", "{}", off.1);
            let unmarked = inject_hook::StartSeen {
                episode: None,
                contract: None,
            };
            assert_eq!(inject_hook::starts_seen(f.channel), [seen, unmarked]);
            assert_eq!(f.counts().await, (2, 0));
            f.close().await;
        }

        #[tokio::test(flavor = "current_thread")]
        async fn handback_episode_isolation() {
            let f = Fixture::create(8_624_531).await;
            let pane = f.pane().await;
            let joined = "p:0/JOINED";
            let answer = f.call(true, input(Some(joined), "status?", 200)).await;
            assert_eq!(answer.1["delivery"], "injected", "{}", answer.1);
            let e0 = f.row(joined).await.episode_key.unwrap();
            let _composer = pane.hold_composer();
            let guid = "p:0/HANDED";
            let answer = f.call(true, input(Some(guid), "status?", 200)).await;
            assert_eq!(answer.1["reason"], "handed_back", "{}", answer.1);
            let queued = queue(&f).await;
            assert_eq!(queued.len(), 1);
            assert_eq!(
                queued[0].text, "status?",
                "the queue entry keeps the person's text"
            );
            assert_eq!(queued[0].reply_context, Some(contract(&f, guid)));
            let q = queued[0].message_id.get().to_string();
            let row = f.row(guid).await;
            assert_eq!(
                (
                    row.episode_key,
                    row.queued_message_id.clone(),
                    row.terminal_seen_at
                ),
                (None, Some(q.clone()), None)
            );
            assert!(row.inject_nonce.is_some(), "the nonce stays for diagnosis");
            assert_eq!(episode_ended(&f, &e0).await, 1);
            assert!(f.row(guid).await.terminal_seen_at.is_none());
            assert!(f.row(joined).await.terminal_seen_at.is_some());
            drop(pane);
            f.close().await;
        }
    }
}

#[tokio::test]
async fn dashboard_tracks_turn_presence_despite_stale_last_tool_pg() {
    use crate::server::routes::{api_transport_tests::pg_route_state, domains};
    use crate::services::tui_o::turn_mode::TestConfirmation;
    use adk_discord::services::discord::turn_presence::supervisor::{
        Supervisor,
        tests::{BUSY, Fake, IDLE, tick_settled},
    };

    const CHANNEL: u64 = 7_651_001;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = CHANNEL.to_string();
    crate::db::agents::insert_agent_channels_for_tests(&pool, "presence", Some(&channel), None)
        .await;
    sqlx::query(
        "INSERT INTO sessions (session_key, instance_id, agent_id, provider, thread_channel_id,
                               status, last_heartbeat, last_tool_at)
         VALUES ('remote7651:AgentDesk-claude-pane', 'fixture', 'presence', 'claude', $1,
                 'turn_active', NOW(), NOW() - INTERVAL '1 day')",
    )
    .bind(channel)
    .execute(&pool)
    .await
    .unwrap();
    let state = pg_route_state(pool, None);
    let app = domains::runtime::router(state.clone())
        .merge(domains::agents::router(state.clone()))
        .with_state(state);
    let _confirmed = TestConfirmation::new(CHANNEL);
    let source = Fake::new(&[CHANNEL], BUSY);
    let mut supervisor = Supervisor::new(source.clone());
    supervisor.presence(CHANNEL);
    let mut observed = Vec::new();
    for reading in [BUSY, IDLE] {
        source.set(CHANNEL, reading);
        tick_settled(&supervisor, CHANNEL).await;
        let mut values = Vec::new();
        for uri in [
            "/agents",
            "/agents/presence/turn",
            "/sessions",
            "/dispatched-sessions?view=live",
            "/agents/diag/presence",
        ] {
            let (status, body) = get(&app, uri).await;
            assert_eq!(status, StatusCode::OK, "{uri} {body}");
            values.push(body);
        }
        observed.push(json!([
            values[0]["agents"][0]["visual_status_code"],
            values[1]["turn_presence"]["activity"],
            values[1]["status"],
            values[2]["sessions"][0]["status"],
            values[3]["sessions"][0]["status"],
            values[4]["visual_status_code"],
        ]));
    }
    assert_eq!(
        observed,
        [
            json!([
                "active",
                "busy",
                "turn_active",
                "turn_active",
                "turn_active",
                "active"
            ]),
            json!([
                "idle-no-pending",
                "idle",
                "idle",
                "idle",
                "idle",
                "idle-no-pending"
            ]),
        ]
    );
}
