use std::sync::Arc;

use axum::http::StatusCode;
use serde_json::{Value, json};

use super::tests::{deliver, get, post, router};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::provider::ProviderKind;
#[cfg(unix)]
use crate::services::chat::queue::input_owner::restart_gate::Gate;
use crate::services::chat::status::register_bot_auth_for_tests;

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_channels_antigravity_new_session_pg() {
    use crate::domain::ids::ChannelId;
    use crate::server::routes::agents_turn_target::{
        handoff_parent_turn_id, resolve_agent_turn_target,
    };
    use crate::services::chat::admin_host_guard::tests::api_child;
    use crate::services::chat::status::test_support::HeadlessHost;

    if !api_child(concat!(
        module_path!(),
        "::provider_channels_antigravity_new_session_pg"
    )) {
        return;
    }
    let agent = "thread-start-agent";
    let channel = ChannelId::new(9_747_301);
    let agy = channel.to_string();
    let thread = ChannelId::new(9_747_302);
    let host = HeadlessHost::with_thread(channel, thread, ProviderKind::Antigravity).await;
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
    let refused = async |request: Value| {
        let uri = format!("/agents/{agent}/turn/start");
        let (status, body) = post(&app, &uri, &request.to_string()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["status"], "invalid_target");
        assert_eq!(body["ok"], false);
    };
    refused(json!({"channel_id":agy,"prompt":"direct-new-session","new_session":true})).await;
    {
        let _hosts = crate::config::session_hosts::force_for_test(
            Some("test-node"),
            &[(channel.get(), "test-node")],
        );
        refused(json!({
            "channel_id":thread.to_string(), "prompt":"콜드 스레드에서 첫 요청을 처리해 줘",
            "source":"wake-watch", "origin_id":"cold-thread-start"
        }))
        .await;
    }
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
    use crate::domain::ids::ChannelId;
    use crate::server::routes::agents::agent_handoff;
    use crate::server::routes::agents_turn_target::{delegation_requester, handoff_parent_turn_id};
    use crate::services::agents::{
        delegation::{DelegationTerms, handoff_origin, record_target},
        input_result::metadata_receipt_origins,
    };
    use crate::services::chat::{
        admin_host_guard::tests::api_child,
        input_mailbox_for_test, runtime_store,
        status::{
            claim_kinded, end_turn,
            test_support::{HeadlessHost, admit_child_thread},
        },
    };
    use crate::services::{agent_protocol::RuntimeHandoffKind, turn_orchestrator::ActiveTurnKind};
    use axum::{
        Json,
        extract::{Path, State},
    };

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

    use crate::db::agents::{channel_ai, finish_switch};
    use crate::server::routes::agents_turn_target::resolve_agent_turn_target;
    use ProviderKind::{Claude, Codex};
    let switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
    channel_ai(&host.pool, requester.get(), parent.get(), &Claude, None)
        .await
        .unwrap();
    channel_ai(
        &host.pool,
        parent.get(),
        parent.get(),
        &Claude,
        Some(&Codex),
    )
    .await
    .unwrap();
    let pending = delegation_requester(
        &host.pool,
        &host.registry,
        AGENT,
        true,
        Some(&parent.to_string()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(pending.provider, Claude);
    finish_switch(&host.pool, parent.get(), &Claude, &Codex)
        .await
        .unwrap();
    let target = resolve_agent_turn_target(
        &host.pool,
        Some(&host.registry),
        AGENT,
        None,
        Some(&requester.to_string()),
    )
    .await
    .unwrap();
    assert_eq!(target.provider, Claude);
    assert_eq!(target.logical_channel(), parent.get());
    channel_ai(
        &host.pool,
        parent.get(),
        parent.get(),
        &Codex,
        Some(&Claude),
    )
    .await
    .unwrap();
    finish_switch(&host.pool, parent.get(), &Codex, &Claude)
        .await
        .unwrap();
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
    host.hold_owner_wakes();
    let generation = runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "5").unwrap();
    let _worker = claim_kinded(&host.shared, worker.get(), ActiveTurnKind::UserOrAgent).await;
    let worker_id = {
        let prompt = "delegate worker parent fixture";
        let body = json!({
            "from_agent_id": AGENT,
            "prompt": prompt,
            "from_channel_id": requester.get()
        });
        let handoff = Box::pin(agent_handoff(
            State(state),
            Path(AGENT.to_owned()),
            Default::default(),
            Json(serde_json::from_value(body).unwrap()),
        ));
        let (status, Json(response)) = handoff.await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert_eq!(response["channel_id"], worker.to_string());
        let owner = input_mailbox_for_test(&host.shared, worker.get())
            .v2_request(|owner| owner.as_ref().unwrap().json())
            .await
            .unwrap();
        let items = owner["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{owner}");
        assert!(
            items[0]["text"].as_str().unwrap().contains(prompt),
            "{owner}"
        );
        let turn = response["turn_id"].as_str().unwrap().to_owned();
        let origin = response["origin_id"].as_str().unwrap().to_owned();
        complete(&turn, AGENT, &worker.to_string(), &[origin]).await;
        sqlx::query("UPDATE turns SET channel_id = $1, thread_id = $2 WHERE turn_id = $3")
            .bind(parent.to_string())
            .bind(worker.to_string())
            .bind(&turn)
            .execute(&host.pool)
            .await
            .unwrap();
        turn
    };
    let delegate_expert = async |linked: Option<&str>, message: u64| {
        let handoff = handoff_origin(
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
        let channel = expert.parse().unwrap();
        let terms = DelegationTerms::from_request(true, AGENT, None, None, None)
            .unwrap()
            .with_parent(linked);
        record_target(&host.pool, handoff.metadata.as_ref(), channel, &terms, None)
            .await
            .unwrap();
        let turn = discord_turn_id(channel, message);
        let origins = metadata_receipt_origins(handoff.metadata.as_ref()).collect::<Vec<_>>();
        complete(&turn, EXPERT, expert, &origins).await;
        turn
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
    let finished = resolve(Some(&requester_id)).await;
    let child_id = delegate_expert(finished.as_deref(), 10).await;
    let no_parent_id = delegate_expert(resolve(None).await.as_deref(), 11).await;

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
    for ch in [requester, other] {
        host.shared.mailboxes.remove_fixture_for_test(ch);
    }
    outbox.abort();
    drop((app, scope, tui, hosts));
    drop(switch);
    host.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_turn_start_opens_after_input_restore_before_provider_reconcile_pg() {
    use crate::domain::ids::ChannelId;
    use crate::services::chat::admin_host_guard::tests::api_child;
    use crate::services::chat::queue::input_owner::restart_gate::BootRestore;
    use crate::services::chat::status::{queue_texts, test_support::HeadlessHost};
    use std::sync::atomic::Ordering::Release;

    if !api_child(concat!(
        module_path!(),
        "::first_turn_start_opens_after_input_restore_before_provider_reconcile_pg"
    )) {
        return;
    }
    let channel = ChannelId::new(9_747_091);
    let host = HeadlessHost::with_thread(
        channel,
        ChannelId::new(channel.get() + 1),
        ProviderKind::Claude,
    )
    .await;
    let _hosts = crate::config::session_hosts::force_for_test(
        Some("test-node"),
        &[(channel.get(), "test-node")],
    );
    let agent = "thread-start-agent";
    crate::db::agents::insert_agent_channels_for_tests(
        &host.pool,
        agent,
        Some(&channel.to_string()),
        None,
    )
    .await;
    let generation = crate::services::chat::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "5").unwrap();
    host.hold_owner_wakes();
    let app = router(Some(host.pool.clone()), Some(host.registry.clone()));
    let uri = format!("/agents/{agent}/turn/start");
    let body = json!({"channel_id":channel.to_string(),"prompt":"first question","origin_id":"first question"}).to_string();
    let start = || post(&app, &uri, &body);
    let held = async || {
        let (status, body) = start().await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(body["error"], "provider runtime is not ready");
        assert!(queue_texts(&host.shared, channel.get()).await.is_empty());
    };
    let restart = &host.shared.restart;
    restart.reconcile_done.store(false, Release);
    held().await;
    let restore = BootRestore::begin(&host.shared);
    crate::services::chat::recovery::boot::queued::restore_queued_work(
        &host.shared,
        &ProviderKind::Claude,
    )
    .await;
    held().await;
    drop(restore);
    for fence in [&restart.restart_pending, &restart.shutting_down] {
        fence.store(true, Release);
        held().await;
        fence.store(false, Release);
    }
    let (status, body) = start().await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        queue_texts(&host.shared, channel.get()).await,
        ["first question"]
    );
    drop(app);
    host.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turn_start_refusals_and_new_session_contract_pg() {
    use crate::domain::ids::ChannelId;
    use crate::services::chat::admin_host_guard::tests::api_child;
    use crate::services::chat::status::{
        queue_texts,
        test_support::{HeadlessHost, admit_child_thread},
    };
    use crate::services::chat::{input_mailbox_for_test, input_owner_installed_for_test};
    use crate::services::tui_o::cutover::intake_route;

    if !api_child(concat!(
        module_path!(),
        "::turn_start_refusals_and_new_session_contract_pg"
    )) {
        return;
    }
    let provider = ProviderKind::Claude;
    let parent = ChannelId::new(9_747_101);
    let thread = ChannelId::new(parent.get() + 1);
    let host = HeadlessHost::with_thread(parent, thread, provider.clone()).await;
    let _hosts = crate::config::session_hosts::force_for_test(
        Some("test-node"),
        &[(parent.get(), "test-node")],
    );
    let kind = intake_route::provider_kind(provider.as_str()).unwrap();
    let _admitted = admit_child_thread(parent, thread, kind);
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
    let uri = format!("/agents/{agent}/turn/start");
    let request = json!({
        "channel_id":thread.to_string(), "prompt":"콜드 스레드에서 첫 요청을 처리해 줘",
        "source":"wake-watch", "origin_id":"cold-thread-start"
    });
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
    {
        let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
        crate::config_live_reload::install(serde_json::from_value(json!({
            "server": {},
            "discord": {"bots": {"provider_2": {"provider":"codex"}}},
            "agents": [{"id":agent, "name":agent, "channels":{"claude":{"id":parent.to_string()}}}]
        })).unwrap());
        let mut explicit = request.clone();
        explicit["provider"] = json!("codex");
        let (status, body) = post(&app, &uri, &explicit.to_string()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        let _switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
        let (status, body) = post(&app, &uri, &explicit.to_string()).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(body["retryable"], true);
    }
    host.shared.settings.write().await.allowed_channel_ids = vec![other];
    let denied = post(&app, &uri, &request.to_string()).await;
    assert_eq!(denied.0, StatusCode::FORBIDDEN, "{}", denied.1);
    crate::db::agents::channel_ai(&host.pool, thread.get(), parent.get(), &provider, None)
        .await
        .unwrap();
    for listed in [other, thread.get()] {
        host.shared.settings.write().await.allowed_channel_ids = vec![listed];
        let saved = post(&app, &uri, &request.to_string()).await;
        assert_eq!(saved.0, StatusCode::FORBIDDEN, "{listed}: {}", saved.1);
    }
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
        let invalid =
            json!({"channel_id":other.to_string(), "prompt":"stay closed","new_session":true});
        let answer = post(&app, &uri, &invalid.to_string()).await;
        assert_eq!(answer.0, StatusCode::FORBIDDEN, "{}", answer.1);
        assert_eq!(
            answer.1["error"],
            format!("thread {other} is archived or locked")
        );
    }
    let clears = async || -> Vec<String> {
        sqlx::query_scalar(
            "SELECT detail->>'channel_id' FROM audit_logs WHERE action='reset'
             AND detail->>'reason'='turn/start:new_session' AND detail->>'outcome'='cleared'
             AND actor LIKE 'api:%' ORDER BY 1",
        )
        .fetch_all(&host.pool)
        .await
        .unwrap()
    };
    let mailbox = input_mailbox_for_test(&host.shared, parent.get());
    assert_eq!(input_owner_installed_for_test(&mailbox).await, Ok(false));
    for channel in [parent, thread] {
        assert!(queue_texts(&host.shared, channel.get()).await.is_empty());
    }
    assert!(clears().await.is_empty());

    let generation = crate::services::chat::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "5").unwrap();
    let fresh = json!({
        "channel_id":parent.to_string(), "new_session":true, "prompt":"fresh-context-9747",
        "source":"wake-watch", "origin_id":"reset-in-place",
        "metadata":{"routine_id":"fixture-routine"}
    })
    .to_string();
    let start = || post(&app, &uri, &fresh);
    host.shared.restart.legacy_deferred_begin();
    let (status, body) = start().await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(clears().await.is_empty());
    assert!(queue_texts(&host.shared, parent.get()).await.is_empty());
    host.shared.restart.legacy_deferred_rollback();

    host.hold_owner_wakes();
    let writer_hold = Gate::begin(&host.shared, parent, false).unwrap();
    let (first, second) = tokio::join!(start(), start());
    let replay = start().await;
    for answer in [&first, &second, &replay] {
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        assert_eq!(answer.1["channel_id"], parent.to_string());
        assert_eq!(answer.1["status"], "accepted");
        assert_eq!(answer.1["turn_id"], first.1["turn_id"]);
    }
    assert_ne!(
        first.1["session_cleared"] == true,
        second.1["session_cleared"] == true
    );
    assert_ne!(replay.1["session_cleared"], true);
    assert_eq!(clears().await, [parent.to_string()]);
    assert_eq!(
        queue_texts(&host.shared, parent.get()).await,
        ["fresh-context-9747"]
    );
    drop((writer_hold, app));
    host.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn owner_channel_deliver_is_admitted_pg() {
    use crate::services::chat::button_cards::fixtures::{continuation_edit, pending_continuation};
    use crate::services::chat::cards::receipt::settle;
    use crate::services::chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests;
    use crate::services::chat::status::{queue_texts, register_inject_runtime, test_support};
    use crate::services::turn_orchestrator::QueuePersistenceContext;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use adk_chat::services::chat::actions::stop::command_text;
    use adk_chat::services::chat::input::start::{
        install_root_recovery_launch, test_support::replay_start::OwnedEnd, wake_drive_for_test,
    };
    use adk_chat::services::chat::stop::begin_user_stop;
    use tokio::sync::Notify;
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 7_896_402;
    let agent = "owner-deliver-agent";
    let mut config = crate::config::Config::default();
    config.agents = serde_json::from_value(json!([{
        "id":agent,"name":"Relay","provider":"claude","channels":{"claude":channel.to_string()}
    }]))
    .unwrap();
    crate::config_live_reload::install(config);
    let _hosted = crate::services::chat::status::HostedReadyChannel::claude(channel);
    crate::db::agents::insert_agent_channels_for_tests(
        &pool,
        agent,
        Some(&channel.to_string()),
        None,
    )
    .await;
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    let shared = register_inject_runtime(&registry, &[channel], Some(pool.clone())).await;
    let _gateway = test_support::gateway_ready_for_tests(&shared, &[channel]).await;
    let generation = crate::services::chat::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "1").unwrap();
    let id = crate::domain::ids::ChannelId::new(channel);
    crate::services::chat::host_defer_gate::tests::map_channel(&shared, id, "owner-deliver").await;
    crate::services::chat::status::end_turn(&shared, channel).await;
    assert!(queue_texts(&shared, channel).await.is_empty());
    let previous = set_owner_wake_for_tests(id, Some(Arc::new(|| {})));
    let mailbox =
        crate::services::turn_orchestrator::ChannelMailboxRegistry::global_handle(id).unwrap();
    let hashes = registry
        .registered_token_hashes(&ProviderKind::Claude)
        .await;
    assert_eq!(hashes.len(), 1);
    let persistence = QueuePersistenceContext::new(&ProviderKind::Claude, &hashes[0], None);
    mailbox.v2_ensure_channel(&persistence, id).await.unwrap();
    let app = router(Some(pool.clone()), Some(registry));
    let continuation = |message| pending_continuation(&pool, channel, message);
    let pending = continuation(10).await;
    let input = json!({"text":"지금 턴에 합류해 줘", "author_discord_user_id":"200",
        "source":"imessage", "origin_id":"owner-deliver-origin"});
    let body = input.to_string();
    let admitted = || deliver(&app, agent, &body);
    let first = admitted().await;
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
    assert_eq!(first.1["delivery"], "queued", "{}", first.1);
    let replay = admitted().await;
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
    assert_eq!(obligation.source, "external");
    assert!(state["items"][0]["reply_context"].is_null());
    let stop = async || {
        command_text(&begin_user_stop(&shared, &ProviderKind::Claude, id, "!stop", 7).await)
    };
    let followup = async |origin: &str| {
        let mut next = input.clone();
        next["origin_id"] = json!(origin);
        next["text"] = json!(origin);
        let reply = deliver(&app, agent, &next.to_string()).await;
        assert_eq!(reply.1["delivery"], "queued", "{}", reply.1);
    };
    let run_followup = async |expected: &str| {
        assert_eq!(queue_texts(&shared, channel).await, [expected]);
        let (sent, delivered) = tokio::sync::oneshot::channel();
        let _launch = install_root_recovery_launch(
            id,
            Box::new(move |owner, text| {
                let text = text.to_owned();
                tokio::spawn(async move {
                    owner.settle(OwnedEnd::HandOff).await;
                    sent.send(text).unwrap();
                });
                Ok(())
            }),
        );
        wake_drive_for_test(&shared, id);
        assert_eq!(await_within(delivered, WAIT_CAP).await.unwrap(), expected);
        assert!(queue_texts(&shared, channel).await.is_empty());
    };
    let withdrawn = async |message: u64, card: Value, claimed: bool| {
        let edit = continuation_edit(&pool, channel, message).await;
        if claimed {
            assert_eq!(edit["content"], "");
            assert_eq!(edit["embeds"][0]["title"], "모델 확인");
            assert_eq!(edit["embeds"][0]["description"], card["notice"]);
        } else {
            assert!(edit.get("content").is_none() && edit.get("embeds").is_none());
        }
        let button = &edit["components"][0]["components"][0];
        assert_eq!(button["label"], "이어서 하기");
        assert_ne!(button["disabled"], true);
        let (status, reply) = deliver(&app, agent, &card.to_string()).await;
        assert_eq!(
            (status, reply["error"].as_str()),
            (StatusCode::FORBIDDEN, Some("invalid_card_input"))
        );
    };
    let stopped = "시작하기 전에 멈췄어요.";
    assert_eq!(stop().await, stopped);
    withdrawn(10, pending, false).await;
    assert!(queue_texts(&shared, channel).await.is_empty());

    let pending = continuation(20).await;
    assert_eq!(stop().await, "이어가지 않을게요.");
    withdrawn(20, pending, false).await;
    assert!(queue_texts(&shared, channel).await.is_empty());
    followup("after-reservation").await;
    run_followup("after-reservation").await;

    let card = continuation(30).await;
    let body = card.to_string();
    let send = || deliver(&app, agent, &body);
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let probe = super::DeliveryProbe {
        entered: Some(entered.clone()),
        release: Some(release.clone()),
        ..Default::default()
    };
    let late = async {
        entered.notified().await;
        let mut stopping = std::pin::pin!(stop());
        assert!(futures::poll!(&mut stopping).is_pending());
        release.notify_one();
        stopping.await
    };
    let claimed = super::DELIVERY_PROBE_FOR_TEST.scope(probe, send());
    let (answer, reply) = await_within(async { tokio::join!(late, claimed) }, WAIT_CAP).await;
    assert_eq!(answer, stopped);
    assert_eq!(reply.0, StatusCode::OK, "{}", reply.1);
    assert_eq!(reply.1["delivery"], "queued", "{}", reply.1);
    settle(&pool, &card, reply.0.as_u16(), &reply.1, "unknown")
        .await
        .unwrap();
    withdrawn(30, card, true).await;
    assert!(queue_texts(&shared, channel).await.is_empty());
    followup("after-handoff").await;
    run_followup("after-handoff").await;

    followup("new-input").await;
    let behind = continuation(35).await;
    let reply = deliver(&app, agent, &behind.to_string()).await;
    assert_eq!(reply.1["delivery"], "queued", "{}", reply.1);
    settle(&pool, &behind, reply.0.as_u16(), &reply.1, "unknown")
        .await
        .unwrap();
    let closed = continuation_edit(&pool, channel, 35).await;
    assert_eq!(closed["content"], "계정이 바뀌어 자동으로 이어 가요");
    assert_eq!(closed["embeds"], json!([]));
    assert_eq!(closed["components"], json!([]));
    followup("unrelated").await;
    assert_eq!(stop().await, stopped);
    withdrawn(35, behind, true).await;
    run_followup("unrelated").await;

    let pending = continuation(40).await;
    let token = Arc::new(crate::services::provider::CancelToken::new());
    mailbox
        .restore_active_turn(token, crate::domain::ids::UserId::new(200), 41.into())
        .await;
    let _ = stop().await;
    withdrawn(40, pending, false).await;
    assert!(queue_texts(&shared, channel).await.is_empty());
    set_owner_wake_for_tests(id, previous);
    drop(app);
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn origin_retry_audits_the_already_delivered_input_once_pg() {
    assert_origin_retry_audits_once(false).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn origin_retry_recovers_an_audit_when_staging_failed_pg() {
    assert_origin_retry_audits_once(true).await;
}

#[cfg(unix)]
async fn assert_origin_retry_audits_once(staging_failed: bool) {
    use crate::services::chat::status::{hold_busy_channel, register_inject_runtime};
    use std::sync::atomic::Ordering;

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
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    let shared = register_inject_runtime(&registry, &[channel], Some(pool.clone())).await;
    let _busy = hold_busy_channel(&shared, channel).await;
    let app = router(Some(pool.clone()), Some(registry));
    let body = json!({
        "text": "deliver once", "author_discord_user_id": "200",
        "source": "imessage", "origin_id": origin,
    })
    .to_string();
    let probe = super::DeliveryProbe::default();
    let send = || super::DELIVERY_PROBE_FOR_TEST.scope(probe.clone(), deliver(&app, agent, &body));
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
        super::tests::retry_across_nodes(&pool, &pending, &probe, send, count_audits).await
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

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn different_origin_ids_accept_equal_text_inside_the_dedup_window_pg() {
    use crate::services::chat::status::{hold_busy_channel, register_inject_runtime};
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
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    let shared = register_inject_runtime(&registry, &[channel], Some(pool.clone())).await;
    let _busy = hold_busy_channel(&shared, channel).await;
    let app = router(Some(pool.clone()), Some(registry));
    let text = "한 번 더 확인해 줘";
    let mut turns = Vec::new();
    for origin in [
        Some("equal-origin-first"),
        Some("equal-origin-second"),
        None,
    ] {
        let input = json!({"text":text, "author_discord_user_id":"200",
            "source":"imessage", "origin_id":origin});
        let (status, body) = deliver(&app, "equal-origin-agent", &input.to_string()).await;
        assert_eq!(status, StatusCode::OK, "{origin:?}: {body}");
        assert_eq!(body["delivery"], "queued", "{origin:?}: {body}");
        turns.push((body["turn_id"].clone(), text.to_string()));
    }
    let handle = crate::services::turn_orchestrator::ChannelMailboxRegistry::global_handle(
        crate::domain::ids::ChannelId::new(channel),
    )
    .unwrap();
    let queue = handle
        .v2_request(|slot| Ok(slot.as_ref().ok_or("owner absent")?.snapshot.items.clone()))
        .await
        .unwrap();
    let queued: Vec<_> = queue
        .into_iter()
        .map(|item| {
            (
                json!(format!("discord:{channel}:{}", item.message_id)),
                item.text,
            )
        })
        .collect();
    assert_eq!(queued, turns);
    drop(app);
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_reply_queued_behind_a_busy_turn_is_a_claimable_singleton_pg() {
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let cc = 6_813_001_u64;
    let seed = crate::db::agents::insert_agent_channels_for_tests;
    seed(&pool, "head-agent", Some(&cc.to_string()), None).await;
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    use crate::services::chat::status::{end_turn, hold_busy_channel, register_inject_runtime};
    let shared = register_inject_runtime(&registry, &[cc], Some(pool.clone())).await;
    let _busy = hold_busy_channel(&shared, cc).await;
    let app = router(Some(pool), Some(registry));

    let input = |text: &str| json!({"text": text, "author_discord_user_id": "200"}).to_string();
    let (_, first) = deliver(&app, "head-agent", &input("first status?")).await;
    let (_, second) = deliver(&app, "head-agent", &input("status?")).await;
    for delivered in [&first, &second] {
        assert_eq!(delivered["delivery"], "queued", "{delivered}");
    }
    end_turn(&shared, cc).await;

    let channel = crate::domain::ids::ChannelId::new(cc);
    let handle = ChannelMailboxRegistry::global_handle(channel).expect("intake mailbox");
    let queue = handle
        .v2_request(|slot| Ok(slot.as_ref().ok_or("owner absent")?.snapshot.items.clone()))
        .await
        .unwrap();
    assert_eq!(queue.len(), 2);
    for (item, result) in queue.iter().zip([first, second]) {
        assert_eq!(item.source_message_ids, [item.message_id]);
        assert_eq!(
            result["turn_id"],
            format!("discord:{cc}:{}", item.message_id)
        );
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn an_http_input_waits_behind_the_queued_agy_input_pg() {
    use crate::services::chat::status::{
        end_turn, hold_busy_channel, queue_texts, register_inject_runtime_for_provider,
    };
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use adk_chat::services::chat::input::start::install_root_recovery_launch;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 9_307_101_u64;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ($1, $1, 'antigravity', $2)",
    )
    .bind("agy-order-agent")
    .bind(channel.to_string())
    .execute(&pool)
    .await
    .unwrap();
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    let shared = register_inject_runtime_for_provider(
        &registry,
        &[channel],
        Some(pool.clone()),
        ProviderKind::Antigravity,
    )
    .await;
    let destination = crate::domain::ids::ChannelId::new(channel);
    let capture_launch = || {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let guard = install_root_recovery_launch(
            destination,
            Box::new(move |owner, text| {
                tx.send((owner, text.to_owned()))
                    .map_err(|_| "launch receiver dropped".to_owned())
            }),
        );
        (guard, rx)
    };
    let (first_guard, first_launch) = capture_launch();
    let _busy = hold_busy_channel(&shared, channel).await;
    let app = router(Some(pool.clone()), Some(registry));
    let send = async |text: &str| {
        let input = json!({"text": text, "author_discord_user_id": "200"}).to_string();
        deliver(&app, "agy-order-agent", &input).await
    };
    let (status, first) = send("first").await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["reason"], "accepted", "{first}");
    end_turn(&shared, channel).await;

    let (status, second) = send("second").await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["delivery"], "queued", "{second}");
    assert_eq!(queue_texts(&shared, channel).await, ["first", "second"]);
    let (owner, text) = await_within(first_launch, WAIT_CAP).await.unwrap();
    assert_eq!(text, "first");
    drop(first_guard);
    let (_second_guard, second_launch) = capture_launch();
    owner.complete_locally().await;
    let (owner, text) = await_within(second_launch, WAIT_CAP).await.unwrap();
    assert_eq!(text, "second");
    owner.complete_locally().await;
    assert!(queue_texts(&shared, channel).await.is_empty());
    end_turn(&shared, channel).await;
    drop(app);
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_delivery_is_audited_once_through_insert_failures_pg() {
    super::tests::assert_delivery_audit_survives_insert_failures().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn turn_start_rejects_dm_user_id_without_starting_in_the_channel_pg() {
    use crate::services::chat::status::{queue_texts, register_inject_runtime};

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
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    let shared = register_inject_runtime(&registry, &[channel], Some(pool.clone())).await;
    let app = router(Some(pool.clone()), Some(registry));
    let start = json!({"prompt": "status?", "dm_user_id": "100000000000000001"}).to_string();
    let (status, body) = post(&app, "/agents/dm-start-agent/turn/start", &start).await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(queue_texts(&shared, channel).await.is_empty());

    drop(app);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn target_and_author_gates_run_at_the_route_boundary_pg() {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let (cc, cdx) = (6_245_101_u64, 6_245_102_u64);
    let _screen = crate::config::session_hosts::screen_test_support::Screen::new([
        (cc, "claude"),
        (cdx, "codex"),
    ]);
    let (cc_id, cdx_id) = (cc.to_string(), cdx.to_string());
    let seed = crate::db::agents::insert_agent_channels_for_tests;
    seed(&pool, "deliver-agent", Some(&cc_id), Some(&cdx_id)).await;
    seed(&pool, "unbound-agent", None, None).await;
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    register_bot_auth_for_tests(&registry, "claude", cc, Some(100), vec![200], false).await;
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
        ("deliver-agent", with(json!({})), StatusCode::UNPROCESSABLE_ENTITY, "invalid_target"),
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

    use axum::Router;
    use axum::http::StatusCode;
    use serde_json::{Value, json};
    use sqlx::PgPool;

    use super::super::DeliveryProbe;
    use super::super::tests::deliver_with_probe;
    use super::{Arc, TestPostgresDb, router};
    use crate::db::imsg_reply::{Obligation, read_obligation};
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::SharedData;
    use crate::services::chat::status::{
        BusyChannel, hold_busy_channel, queue_texts, register_inject_runtime,
        set_human_input_auth_for_tests,
    };

    type Answer = (StatusCode, Value);

    struct Fixture {
        db: TestPostgresDb,
        pool: PgPool,
        peer: PgPool,
        app: Router,
        shared: Arc<SharedData>,
        channel: u64,
        calls: Arc<AtomicUsize>,
    }

    impl Fixture {
        async fn create(channel: u64) -> Self {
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
            let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
            let shared =
                register_inject_runtime(&registry, &[channel, channel + 100], Some(pool.clone()))
                    .await;
            let app = router(Some(pool.clone()), Some(registry));
            Self {
                db,
                pool,
                peer,
                app,
                shared,
                channel,
                calls: Arc::new(AtomicUsize::new(0)),
            }
        }

        fn probe(&self) -> DeliveryProbe {
            DeliveryProbe {
                calls: self.calls.clone(),
                ..Default::default()
            }
        }

        async fn busy(&self) -> BusyChannel {
            hold_busy_channel(&self.shared, self.channel).await
        }

        async fn call(&self, body: Value) -> Answer {
            deliver_with_probe(&self.app, "s1a-agent", self.probe(), &body).await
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
            self.pool.close().await;
            self.peer.close().await;
            self.db.drop().await;
        }
    }

    fn input(origin: &str, text: &str, author: u64) -> Value {
        json!({
            "text": text, "author_discord_user_id": author.to_string(),
            "source": "imessage", "origin_id": origin,
        })
    }

    #[tokio::test(flavor = "current_thread")]
    async fn external_origin_normalization_and_collision() {
        let f = Fixture::create(8_624_503).await;
        let _busy = f.busy().await;
        let long = "g".repeat(257);
        assert_eq!(
            f.call(input(&long, "status?", 200)).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(f.counts().await, (0, 0));
        f.assert_calls(0);
        let original = f.call(input("MiXeD-GUID", "  status?\n", 200)).await;
        assert_eq!(original.0, StatusCode::OK, "{}", original.1);
        let mut normalized = input("MiXeD-GUID", "status?", 200);
        normalized["source"] = json!(" imessage ");
        assert_eq!(
            f.call(normalized).await,
            original,
            "actual trimmed delivery bytes determine the hash"
        );
        let conflict = f.call(input("MiXeD-GUID", "different text", 200)).await;
        assert_eq!(conflict.0, StatusCode::CONFLICT, "{}", conflict.1);
        assert_eq!(conflict.1["error"], "origin_conflict");
        f.assert_calls(1);
        let different_case = f.call(input("mixed-guid", "case distinct", 200)).await;
        assert_eq!(different_case.0, StatusCode::OK, "{}", different_case.1);
        assert_eq!(f.row("MiXeD-GUID").await.origin_id, "MiXeD-GUID");
        assert_eq!(f.counts().await, (2, 0));
        f.assert_calls(2);
        f.close().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn s1a_refusal_requires_no_effect_proof() {
        let f = Fixture::create(8_624_507).await;
        let known = input("known-refusal", "status?", 200);
        set_human_input_auth_for_tests(&f.shared, Some(100), Vec::new(), false).await;
        let refused = f.call(known).await;
        assert_eq!(refused.0, StatusCode::FORBIDDEN, "{}", refused.1);
        assert_eq!(f.counts().await, (0, 0));
        assert!(queue_texts(&f.shared, f.channel).await.is_empty());
        set_human_input_auth_for_tests(&f.shared, Some(100), vec![200], false).await;

        let _busy = f.busy().await;
        let uncertain = input("uncertain-refusal", "queue write failed", 200);
        let channel = crate::domain::ids::ChannelId::new(f.channel);
        let persistence = f.shared.queue_persistence_context(&ProviderKind::Claude);
        let handle = f.shared.queue_fixture_parts().0.handle(channel);
        let (path, namespace) =
            crate::services::turn_orchestrator::v2_queue(&persistence, channel).unwrap();
        handle.v2_ensure(path.clone(), namespace).await.unwrap();
        handle
            .v2_request(|slot| {
                slot.as_mut().unwrap().fault =
                    crate::services::turn_orchestrator::queued_head::v2::Fault::Sync;
                Ok(())
            })
            .await
            .unwrap();
        let response = f.call(uncertain.clone()).await;
        assert_eq!(
            response.0,
            StatusCode::SERVICE_UNAVAILABLE,
            "{}",
            response.1
        );
        assert_eq!(response.1["error"], "queue_refused");
        let queued = queue_texts(&f.shared, f.channel).await;
        let row = f.row("uncertain-refusal").await;
        assert_eq!(
            (row.admission.as_str(), row.resolution.as_str()),
            ("unknown", "open"),
            "a settled effect uncertainty is unknown, not proved refusal"
        );
        assert!(row.closed_at.is_none());
        let retry = f.call(uncertain).await;
        assert_eq!(retry.0, StatusCode::ACCEPTED, "{}", retry.1);
        assert_eq!(retry.1["error"], "admission_unknown");
        assert_eq!(
            queue_texts(&f.shared, f.channel).await,
            queued,
            "the unknown retry adds no second effect"
        );
        f.assert_calls(1);
        assert_eq!(f.counts().await, (1, 0));
        f.close().await;
    }

    async fn stored_card(f: &Fixture, message: i64, token: &str, pending: Option<&Value>) {
        sqlx::query(
            "INSERT INTO discord_chat_cards(card_token,agent_id,channel_id,provider,card_message_id,
                revision,displayed_revision,snapshot,pending_origin,pending_payload,pending_user_id,
                delivery_state,expires_at)
             VALUES($1,'s1a-agent',$2,'claude',$3,1,1,$4,$5::jsonb->>'origin_id',$5,200,
                CASE WHEN $5::jsonb IS NULL THEN 'idle' ELSE 'pending' END,'9999-01-01')",
        )
        .bind(token)
        .bind(f.channel as i64)
        .bind(message)
        .bind(json!({"createSurface": {"dataModel": {"start": chrono::Utc::now()}}}))
        .bind(pending)
        .execute(&f.pool)
        .await
        .unwrap();
    }

    async fn card_state(f: &Fixture, token: &str) -> (String, String) {
        sqlx::query_as("SELECT status,delivery_state FROM discord_chat_cards WHERE card_token=$1")
            .bind(token)
            .fetch_one(&f.pool)
            .await
            .unwrap()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn card_claim_without_a_ledger_row_is_undone_and_delivered_once_pg() {
        let f = Fixture::create(8_624_521).await;
        let _busy = f.busy().await;
        let token = "5".repeat(32);
        let body = json!({
            "text": "이어서 진행해 주세요.", "author_discord_user_id": "200", "provider": "claude",
            "channel_id": f.channel.to_string(), "source": "a2ui_card", "auto_continue": "run",
            "origin_id": format!("a2ui:{token}:r1:0"),
        });
        stored_card(&f, 11, &token, Some(&body)).await;
        let guard = "ALTER TABLE imsg_reply_obligations ADD CONSTRAINT cut CHECK (false) NOT VALID";
        sqlx::query(guard).execute(&f.pool).await.unwrap();
        let cut = f.call(body.clone()).await;
        assert_eq!(cut.0, StatusCode::SERVICE_UNAVAILABLE, "{}", cut.1);
        assert_eq!(card_state(&f, &token).await.1, "pending");
        sqlx::query("ALTER TABLE imsg_reply_obligations DROP CONSTRAINT cut")
            .execute(&f.pool)
            .await
            .unwrap();
        let delivered = f.call(body.clone()).await;
        assert_eq!(delivered.0, StatusCode::OK, "{}", delivered.1);
        assert_eq!(f.call(body).await, delivered);
        f.assert_calls(1);
        assert_eq!(f.counts().await, (1, 0));
        f.close().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_stopped_answer_cut_after_its_claim_is_not_sent_again_pg() {
        use crate::db::{chat_cards, imsg_reply};

        let f = Fixture::create(8_624_527).await;
        let token = crate::services::chat::button_cards::fixtures::answer_token(25);
        let origin = format!("a2ui:{token}:r1:0");
        let body = json!({"origin_id": origin, "text": "네"});
        stored_card(&f, 25, &token, Some(&body)).await;
        let identity = imsg_reply::AdmissionIdentity {
            origin_id: &origin,
            agent_id: "s1a-agent",
            channel_id: &f.channel.to_string(),
            person_id: 200,
            request_hash: "v2:cut",
        };
        let claim = Some(("local", &body));
        let claimed = imsg_reply::reserve_card_admission(&f.pool, &identity, claim).await;
        assert!(matches!(claimed, Ok(imsg_reply::CardAdmission::Reserved)));
        let stopped = chat_cards::withdraw_continuation(&f.pool, f.channel).await;
        assert!(!stopped.unwrap().0);
        sqlx::query(
            "UPDATE imsg_reply_obligations SET opened_at=opened_at-interval '3 minutes',
                expires_at=expires_at-interval '3 minutes'",
        )
        .execute(&f.pool)
        .await
        .unwrap();
        chat_cards::app::reconcile(&f.pool, "claude").await.unwrap();
        let kept = ("active".to_owned(), "unknown".to_owned());
        assert_eq!(card_state(&f, &token).await, kept);
        f.close().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_card_cut_around_execution_runs_at_most_once_pg() {
        let f = Fixture::create(8_624_522).await;
        let _busy = f.busy().await;
        let receipt = "INSERT INTO turns(turn_id,channel_id,provider,started_at,finished_at,consumed_origin_ids)
            VALUES('cut-turn',$1,'claude',now(),now(),ARRAY[$2])";
        let archived = "INSERT INTO turns_archive(turn_id,channel_id,provider,started_at,finished_at,consumed_origin_ids)
            VALUES('old-turn',$1,'claude',now(),now(),ARRAY[$2])";
        for (n, receipt, state) in [
            (7, None, "unknown"),
            (8, Some(receipt), "confirmed"),
            (9, Some(archived), "confirmed"),
        ] {
            let token = n.to_string().repeat(32);
            let origin = format!("a2ui:{token}:r1:0");
            let body = json!({
                "text": format!("답 {n}"), "author_discord_user_id": "200", "provider": "claude",
                "channel_id": f.channel.to_string(), "source": "a2ui_card", "origin_id": origin,
                "oneShot": true,
            });
            stored_card(&f, n, &token, Some(&body)).await;
            sqlx::query(
                "INSERT INTO imsg_reply_obligations(origin_id,source,agent_id,channel_id,person_id,
                    request_hash,opened_at,expires_at,execution)
                 SELECT $1,'external','s1a-agent',$2,200,'v2:cut',now()-interval '3 minutes',
                    now()-interval '3 minutes'+interval '24 hours','started'",
            )
            .bind(&origin)
            .bind(f.channel.to_string())
            .execute(&f.pool)
            .await
            .unwrap();
            if let Some(receipt) = receipt {
                sqlx::query(receipt)
                    .bind(f.channel.to_string())
                    .bind(&origin)
                    .execute(&f.pool)
                    .await
                    .unwrap();
            }
            let before = f.calls.load(Ordering::SeqCst);
            for _ in 0..2 {
                crate::db::chat_cards::app::reconcile(&f.pool, "claude")
                    .await
                    .unwrap();
            }
            assert_eq!(card_state(&f, &token).await.1, state, "{n}");
            let sent = f.call(body.clone()).await;
            assert_eq!(f.call(body).await, sent);
            let ran = f.calls.load(Ordering::SeqCst) - before;
            assert_eq!(ran, 0, "{}", sent.1);
        }
        f.close().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn only_a_newly_admitted_message_withdraws_the_open_question_pg() {
        let f = Fixture::create(8_624_523).await;
        let _busy = f.busy().await;
        let question = |n: u64| crate::services::chat::button_cards::fixtures::answer_token(n);
        stored_card(&f, 21, &question(21), None).await;
        set_human_input_auth_for_tests(&f.shared, Some(100), Vec::new(), false).await;
        let refused = f.call(input("typed", "새 글", 200)).await;
        assert_eq!(refused.0, StatusCode::FORBIDDEN, "{}", refused.1);
        assert_eq!(card_state(&f, &question(21)).await.0, "active");
        set_human_input_auth_for_tests(&f.shared, Some(100), vec![200], false).await;
        let typed = f.call(input("typed", "새 글", 200)).await;
        assert_eq!(typed.0, StatusCode::OK, "{}", typed.1);
        assert_eq!(card_state(&f, &question(21)).await.0, "closed");
        stored_card(&f, 22, &question(22), None).await;
        assert_eq!(f.call(input("typed", "새 글", 200)).await, typed);
        assert_eq!(card_state(&f, &question(22)).await.0, "active");
        f.close().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn accepted_answer_survives_a_new_message_and_is_delivered_once_pg() {
        let f = Fixture::create(8_624_525).await;
        let _busy = f.busy().await;
        let token = crate::services::chat::button_cards::fixtures::answer_token(23);
        let body = json!({
            "text": "네", "author_discord_user_id": "200", "provider": "claude",
            "channel_id": f.channel.to_string(), "source": "a2ui_card", "oneShot": true,
            "origin_id": format!("a2ui:{token}:r1:0"),
        });
        stored_card(&f, 23, &token, Some(&body)).await;
        let typed = f.call(input("typed", "새 글", 200)).await;
        assert_eq!(typed.0, StatusCode::OK, "{}", typed.1);
        let kept = ("active".to_owned(), "pending".to_owned());
        assert_eq!(card_state(&f, &token).await, kept);
        let before = f.calls.load(Ordering::SeqCst);
        let answered = f.call(body.clone()).await;
        assert_eq!(answered.0, StatusCode::OK, "{}", answered.1);
        let taken = ("active".to_owned(), "unknown".to_owned());
        assert_eq!(card_state(&f, &token).await, taken);
        assert_eq!(f.call(body).await, answered);
        assert_eq!(f.calls.load(Ordering::SeqCst) - before, 1);
        f.close().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_result_cut_before_the_card_heard_it_is_replayed_pg() {
        let f = Fixture::create(8_624_526).await;
        let _busy = f.busy().await;
        let token = "a".repeat(32);
        let body = json!({
            "text": "답", "author_discord_user_id": "200", "provider": "claude",
            "channel_id": f.channel.to_string(), "source": "a2ui_card", "oneShot": true,
            "origin_id": format!("a2ui:{token}:r1:0"),
        });
        stored_card(&f, 24, &token, Some(&body)).await;
        let admitted = f.call(body.clone()).await;
        assert_eq!(admitted.0, StatusCode::OK, "{}", admitted.1);
        let refused = (
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "author_not_allowed"}),
        );
        let before = f.calls.load(Ordering::SeqCst);
        let audited = json!({
            "pending_audit": {"entity_type": "agent", "entity_id": "s1a-agent", "actor": "200", "detail": {}},
            "response": {"status": 200, "body": &admitted.1}, "kind": "queued",
        });
        let refusal = json!({"status": 403, "body": &refused.1});
        for (admission, stored, answer, left) in [
            ("refused", &refusal, &refused, "pending"),
            ("refused", &refusal, &refused, "unknown"),
            ("admitting", &audited, &admitted, "pending"),
            ("admitting", &audited, &admitted, "unknown"),
        ] {
            sqlx::query(
                "UPDATE imsg_reply_obligations SET opened_at=now()-interval '3 minutes',
                    expires_at=now()-interval '3 minutes'+interval '24 hours',admission=$1,
                    admission_kind=NULL,delivery_confirmed=NULL,admission_result=$2",
            )
            .bind(admission)
            .bind(stored)
            .execute(&f.pool)
            .await
            .unwrap();
            sqlx::query("UPDATE discord_chat_cards SET delivery_state=$1")
                .bind(left)
                .execute(&f.pool)
                .await
                .unwrap();
            crate::db::chat_cards::app::reconcile(&f.pool, "claude")
                .await
                .unwrap();
            assert_eq!(
                card_state(&f, &token).await.1,
                "pending",
                "{admission} {left}"
            );
            assert_eq!(&f.call(body.clone()).await, answer);
        }
        assert_eq!(f.calls.load(Ordering::SeqCst), before);
        f.close().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn s1a_pg_failure_no_effect() {
        let f = Fixture::create(8_624_508).await;
        let _busy = f.busy().await;
        assert_eq!(
            f.call(input("insert-positive", "positive", 200)).await.0,
            StatusCode::OK
        );
        sqlx::raw_sql("CREATE FUNCTION s1a_fail_insert() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 's1a INSERT fault'; END $$; CREATE TRIGGER s1a_insert_fault BEFORE INSERT ON imsg_reply_obligations FOR EACH ROW EXECUTE FUNCTION s1a_fail_insert()")
            .execute(&f.pool).await.unwrap();
        let failed = f
            .call(input("insert-failure", "must not deliver", 200))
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
        let _busy = f.busy().await;
        sqlx::raw_sql("CREATE FUNCTION s1a_fail_settlement() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 's1a settlement fault'; END $$; CREATE TRIGGER s1a_settlement_fault BEFORE UPDATE ON imsg_reply_obligations FOR EACH ROW WHEN (NEW.admission IS DISTINCT FROM OLD.admission) EXECUTE FUNCTION s1a_fail_settlement()")
            .execute(&f.pool).await.unwrap();
        let body = input("settlement-failure", "delivered once", 200);
        let response = f.call(body.clone()).await;
        assert_eq!(
            response.0,
            StatusCode::SERVICE_UNAVAILABLE,
            "{}",
            response.1
        );
        assert_eq!(f.row("settlement-failure").await.admission, "admitting");
        assert_eq!(queue_texts(&f.shared, f.channel).await, ["delivered once"]);
        let retry = f.call(body).await;
        assert_eq!(retry.0, StatusCode::ACCEPTED, "{}", retry.1);
        assert_eq!(retry.1["error"], "admission_pending");
        f.assert_calls(1);
        assert_eq!(f.counts().await, (1, 0));
        f.close().await;
    }
}

#[tokio::test]
async fn dashboard_tracks_turn_presence_despite_stale_last_tool_pg() {
    use crate::server::routes::{api_transport_tests::pg_route_state, domains};
    use crate::services::tui_o::turn_mode::TestConfirmation;
    use adk_chat::services::chat::watch::supervisor::{
        Supervisor,
        tests::{BUSY, Fake, IDLE, tick_settled},
    };

    const CHANNEL: u64 = 7_651_001;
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

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_session_waits_for_the_running_turn_then_starts_the_handoff_pg() {
    use crate::domain::ids::ChannelId;
    use crate::server::routes::agents_turn_target::rotation;
    use crate::services::chat::admin_host_guard::tests::api_child;
    use crate::services::chat::input_mailbox_for_test;
    use crate::services::chat::status::{
        claim_kinded, end_turn, queue_texts,
        test_support::{HeadlessHost, admit_child_thread},
    };
    use crate::services::turn_orchestrator::ActiveTurnKind;

    if !api_child(concat!(
        module_path!(),
        "::new_session_waits_for_the_running_turn_then_starts_the_handoff_pg"
    )) {
        return;
    }
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(9_747_401);
    let thread = ChannelId::new(channel.get() + 1);
    let host = HeadlessHost::with_thread(channel, thread, provider.clone()).await;
    let _hosts = crate::config::session_hosts::force_for_test(
        Some("test-node"),
        &[(channel.get(), "test-node")],
    );
    let kind =
        crate::services::tui_o::cutover::intake_route::provider_kind(provider.as_str()).unwrap();
    let _admitted = admit_child_thread(channel, thread, kind);
    let agent = "thread-start-agent";
    crate::db::agents::insert_agent_channels_for_tests(
        &host.pool,
        agent,
        Some(&channel.to_string()),
        None,
    )
    .await;
    host.hold_owner_wakes();
    let generation = crate::services::chat::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "5").unwrap();
    let app = router(Some(host.pool.clone()), Some(host.registry.clone()));
    let uri = format!("/agents/{agent}/turn/start");
    let handoff = json!({
        "channel_id":channel.to_string(), "new_session":true,
        "prompt":"handoff-9747 continue from the checkpoint", "origin_id":"rotate-own-session"
    })
    .to_string();
    let clears = async || -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_logs WHERE action='reset'
             AND detail->>'reason'='turn/start:new_session' AND detail->>'outcome'='cleared'",
        )
        .fetch_one(&host.pool)
        .await
        .unwrap()
    };
    let running = claim_kinded(&host.shared, channel.get(), ActiveTurnKind::UserOrAgent).await;
    let ask = || post(&app, &uri, &handoff);
    let first = ask().await;
    let replay = ask().await;
    for answer in [&first, &replay] {
        assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
        assert_eq!(answer.1["status"], "queued", "{}", answer.1);
        assert_eq!(answer.1["turn_id"], first.1["turn_id"]);
        assert_ne!(answer.1["session_cleared"], true);
    }
    assert!(!crate::services::provider::cancel_requested(Some(&running)));
    assert_eq!(clears().await, 0);
    assert!(queue_texts(&host.shared, channel.get()).await.is_empty());

    let node = "";
    let mut waits = std::collections::HashMap::new();
    let mut advance = async || {
        let step = rotation::advance::advance_all(&host.registry, &host.pool, node, &mut waits);
        Box::pin(step).await.unwrap()
    };
    let kept = async || -> Vec<String> {
        sqlx::query_scalar(
            "SELECT value::jsonb->>'prompt' FROM kv_meta
             WHERE starts_with(key, 'session-rotation:') ORDER BY key",
        )
        .fetch_all(&host.pool)
        .await
        .unwrap()
    };
    let prompt = "handoff-9747 continue from the checkpoint";
    assert!(advance().await);
    assert_eq!((clears().await, kept().await), (0, vec![prompt.into()]));

    let booted = &host.shared.restart.reconcile_done;
    booted.store(false, std::sync::atomic::Ordering::Release);
    end_turn(&host.shared, channel.get()).await;
    assert!(advance().await, "a restarting node keeps the handoff");
    assert_eq!((clears().await, kept().await), (0, vec![prompt.into()]));

    booted.store(true, std::sync::atomic::Ordering::Release);
    assert!(!advance().await);
    assert_eq!(clears().await, 1);
    assert!(kept().await.is_empty());
    let owner = input_mailbox_for_test(&host.shared, channel.get())
        .v2_request(|owner| owner.as_ref().unwrap().json())
        .await
        .unwrap();
    let admitted = owner["admission_binds"].as_array().unwrap();
    assert_eq!(admitted.len(), 1, "{owner}");
    let text = admitted[0]["context"]["original"]["text"].as_str().unwrap();
    assert!(text.contains(prompt), "{owner}");
    let settled = ask().await;
    assert_eq!(settled.1["turn_id"], first.1["turn_id"]);
    assert_eq!((clears().await, kept().await.len()), (1, 0));

    let _running = claim_kinded(&host.shared, thread.get(), ActiveTurnKind::UserOrAgent).await;
    let refused = json!({
        "channel_id":thread.to_string(), "new_session":true,
        "prompt":"handoff-9747 kept on failure", "origin_id":"rotate-refused"
    })
    .to_string();
    let answer = post(&app, &uri, &refused).await;
    assert_eq!(answer.1["status"], "queued", "{}", answer.1);
    end_turn(&host.shared, thread.get()).await;
    sqlx::query("UPDATE agents SET discord_channel_id = NULL, discord_channel_cc = NULL")
        .execute(&host.pool)
        .await
        .unwrap();
    while advance().await {}
    assert!(!advance().await);
    assert_eq!(kept().await, ["handoff-9747 kept on failure"]);
    let notices: Vec<(String, String)> = sqlx::query_as(
        "SELECT target, content FROM message_outbox WHERE reason_code = 'session_rotation.kept'",
    )
    .fetch_all(&host.pool)
    .await
    .unwrap();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].0, format!("channel:{thread}"));
    assert!(notices[0].1.contains("rotate-refused") && !notices[0].1.contains('\n'));
    drop(app);
    host.close().await;
}

#[cfg(unix)]
mod rotation {
    use std::collections::HashMap;
    use std::time::Duration;

    use crate::domain::ids::ChannelId;
    use axum::{Router, http::StatusCode};
    use serde_json::{Value, json};

    use super::{Gate, post, router};
    use crate::domain::provider::ProviderKind;
    use crate::server::routes::agents_turn_target::rotation::advance::{Waiting, advance_all};
    use crate::services::chat::admin_host_guard::tests::api_child;
    use crate::services::chat::input_mailbox_for_test;
    use crate::services::chat::status::test_support::{HeadlessHost, admit_child_thread};
    use crate::services::chat::status::{claim_kinded, end_turn};
    use crate::services::tui_o::turn_mode::TestConfirmation;
    use crate::services::turn_orchestrator::ActiveTurnKind;

    const AGENT: &str = "thread-start-agent";

    struct Rotating {
        host: HeadlessHost,
        app: Router,
        channel: u64,
        waits: HashMap<String, Waiting>,
    }

    impl Rotating {
        async fn new(channel: u64, provider: ProviderKind) -> Self {
            let (id, thread) = (ChannelId::new(channel), ChannelId::new(channel + 1));
            let host = HeadlessHost::with_thread(id, thread, provider.clone()).await;
            sqlx::query(
            "INSERT INTO agents (id, name, provider, discord_channel_id) VALUES ($1, $1, $2, $3)",
        )
        .bind(AGENT)
        .bind(provider.as_str())
        .bind(channel.to_string())
        .execute(&host.pool)
        .await
        .unwrap();
            host.hold_owner_wakes();
            let generation = crate::services::chat::runtime_store::generation_path().unwrap();
            std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
            std::fs::write(generation, "5").unwrap();
            let app = router(Some(host.pool.clone()), Some(host.registry.clone()));
            Self {
                host,
                app,
                channel,
                waits: HashMap::new(),
            }
        }

        async fn ask(&self, origin: &str) -> Value {
            let body = json!({
                "channel_id":self.channel.to_string(), "new_session":true,
                "prompt":format!("handoff {origin}"), "origin_id":origin
            })
            .to_string();
            let uri = format!("/agents/{AGENT}/turn/start");
            let (status, answer) = post(&self.app, &uri, &body).await;
            assert_eq!(status, StatusCode::OK, "{answer}");
            answer
        }

        async fn advance(&mut self) -> bool {
            let step = advance_all(&self.host.registry, &self.host.pool, "", &mut self.waits);
            Box::pin(step).await.unwrap()
        }

        fn elapse_minute(&mut self) {
            for wait in self.waits.values_mut() {
                wait.since -= Duration::from_secs(61);
                if let Some(since) = wait.unknown_since.as_mut() {
                    *since -= Duration::from_secs(61);
                }
            }
        }

        async fn count(&self, sql: &'static str) -> i64 {
            sqlx::query_scalar(sql)
                .fetch_one(&self.host.pool)
                .await
                .unwrap()
        }

        async fn clears(&self) -> i64 {
            self.count(
                "SELECT COUNT(*) FROM audit_logs
             WHERE action='reset' AND detail->>'reason'='turn/start:new_session'",
            )
            .await
        }

        async fn kept(&self) -> i64 {
            self.count("SELECT COUNT(*) FROM kv_meta WHERE starts_with(key, 'session-rotation:')")
                .await
        }

        async fn notices(&self, origin: &str) -> Vec<String> {
            sqlx::query_scalar(
                "SELECT content FROM message_outbox
                 WHERE reason_code='session_rotation.waiting' AND session_key=$1",
            )
            .bind(origin)
            .fetch_all(&self.host.pool)
            .await
            .unwrap()
        }

        async fn owner_input(&self) -> String {
            let owner = input_mailbox_for_test(&self.host.shared, self.channel)
                .v2_request(|owner| owner.as_ref().map(|owner| owner.json()).transpose())
                .await
                .unwrap();
            format!("{owner:?}")
        }

        async fn close(self) {
            drop(self.app);
            self.host.close().await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn new_session_waits_for_an_undelivered_agy_answer_pg() {
        if !api_child(concat!(
            module_path!(),
            "::new_session_waits_for_an_undelivered_agy_answer_pg"
        )) {
            return;
        }
        let mut f = Rotating::new(9_747_501, ProviderKind::Antigravity).await;
        crate::server::routes::agents_input_result::tests::hold_recorded(
            f.channel,
            77,
            &["running".into()],
        );
        let answer = f.ask("rotate-agy").await;
        assert_eq!(answer["status"], "queued", "{answer}");
        assert!(f.advance().await);
        assert_eq!((f.clears().await, f.kept().await), (0, 1));
        f.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn new_session_never_discards_input_that_already_waits_pg() {
        use crate::services::chat::status::queue_texts;
        use crate::services::turn_orchestrator::queued_head::v2_types::{
            AttemptIdentity, AttemptSource, PreparedPayload, TargetIdentity,
        };

        if !api_child(concat!(
            module_path!(),
            "::new_session_never_discards_input_that_already_waits_pg"
        )) {
            return;
        }
        let provider = ProviderKind::Claude;
        let mut f = Rotating::new(9_747_511, provider.clone()).await;
        let _hosts = crate::config::session_hosts::force_for_test(
            Some("test-node"),
            &[(f.channel, "test-node")],
        );
        let kind = crate::services::tui_o::cutover::intake_route::provider_kind(provider.as_str())
            .unwrap();
        let thread = ChannelId::new(f.channel + 1);
        let _admitted = admit_child_thread(ChannelId::new(f.channel), thread, kind);
        let _running = claim_kinded(&f.host.shared, f.channel, ActiveTurnKind::UserOrAgent).await;
        for origin in ["rotate-1", "rotate-2"] {
            let answer = f.ask(origin).await;
            assert_eq!(answer["status"], "queued", "{answer}");
        }
        f.host.shared.restart.legacy_deferred_begin();
        assert!(f.advance().await);
        assert_eq!((f.clears().await, f.kept().await), (0, 2));
        f.host.shared.restart.legacy_deferred_rollback();
        assert!(f.advance().await);
        assert!(f.notices("rotate-2").await.is_empty());
        f.elapse_minute();
        assert!(f.advance().await);
        let active = f.notices("rotate-2").await;
        assert_eq!(active.len(), 1);
        assert!(active[0].contains("답변"));
        assert_eq!(f.ask("rotate-2").await["status"], "queued");
        assert!(f.advance().await);
        assert_eq!(f.notices("rotate-2").await.len(), 1);
        end_turn(&f.host.shared, f.channel).await;

        let writer_hold = Gate::begin(&f.host.shared, ChannelId::new(f.channel), false).unwrap();
        let check_waiting = async |f: &mut Rotating, kept: i64| {
            assert!(f.advance().await);
            assert_eq!((f.clears().await, f.kept().await), (1, kept));
            assert_eq!(
                queue_texts(&f.host.shared, f.channel).await,
                ["handoff rotate-1"]
            );
        };
        check_waiting(&mut f, 1).await;

        let direct = f.ask("rotate-3").await;
        assert_eq!(direct["status"], "queued", "{direct}");
        check_waiting(&mut f, 2).await;

        let attempt = AttemptIdentity {
            nonce: "sent-rotation".into(),
            provider: provider.as_str().into(),
            target: TargetIdentity {
                host: "herdr_core".into(),
                owner: "pane".into(),
                root: "/test".into(),
                execution_nonce: "run".into(),
            },
            source: AttemptSource::PreSource {
                expected_session_id: None,
                expected_transcript: None,
                binding_watermark: None,
            },
        };
        let payload = PreparedPayload {
            frame: "frame".into(),
            digest: "digest".into(),
            attribution: json!({}),
            followers: Vec::new(),
        };
        let sent_at = chrono::Utc::now().timestamp_millis() as u64;
        input_mailbox_for_test(&f.host.shared, f.channel)
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                let key = owner.reserve(attempt, payload)?;
                owner.arm(&key, sent_at).map(drop)
            })
            .await
            .unwrap();
        check_waiting(&mut f, 2).await;
        let mailbox = input_mailbox_for_test(&f.host.shared, f.channel);
        mailbox
            .v2_request(|slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                let key = owner.active_attempt()?;
                owner.retain_native_custody(&key, std::slice::from_ref(&key.identity), false)
            })
            .await
            .unwrap();
        assert!(f.advance().await);
        let reasons = f.notices("rotate-2").await;
        assert_eq!(reasons.len(), 2);
        assert!(reasons.iter().any(|text| text.contains("글")));
        assert!(f.notices("rotate-3").await.is_empty());
        f.host.shared.restart.legacy_deferred_begin();
        assert!(f.advance().await);
        f.host.shared.restart.legacy_deferred_rollback();
        f.elapse_minute();
        assert!(f.advance().await);
        assert_eq!(f.ask("rotate-2").await["status"], "queued");
        assert!(f.advance().await);
        assert_eq!(f.notices("rotate-2").await.len(), 2);
        let other = f.notices("rotate-3").await;
        assert_eq!(other.len(), 1);
        assert!(other[0].contains("글"));
        assert!(mailbox.try_snapshot().await.unwrap().holds_input());
        assert!(queue_texts(&f.host.shared, f.channel).await.is_empty());
        assert_eq!((f.clears().await, f.kept().await), (1, 2));
        drop(writer_hold);
        f.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn new_session_recovers_an_answer_across_restart_pg() {
        use crate::services::chat::finish::test_support::native_turn::*;
        use crate::services::chat::shared_state::ChannelOwners;
        use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
        use adk_chat::services::chat::input::start::test_support::owner_input::recover;
        use std::io::Write;

        if !api_child(concat!(
            module_path!(),
            "::new_session_recovers_an_answer_across_restart_pg"
        )) {
            return;
        }
        let mut f = Rotating::new(9_747_541, ProviderKind::Claude).await;
        let channel = f.channel;
        let cid = ChannelId::new(channel);
        let _hosts = crate::config::session_hosts::force_for_test(
            Some("test-node"),
            &[(channel, "test-node")],
        );
        let kind = crate::services::tui_o::cutover::intake_route::provider_kind("claude").unwrap();
        let _admitted = admit_child_thread(cid, ChannelId::new(channel + 1), kind);
        let root = crate::config::runtime_root()
            .unwrap()
            .canonicalize()
            .unwrap();
        let authority =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let old = r3_boot(&root, &authority, &f.host.pool, 1);
        let path = root.join("runtime/delayed-answer.jsonl");
        let mut transcript = std::fs::File::create(&path).unwrap();
        let mut pane = target(&root, "fixture-pane", NONCE);
        pane["host"] = json!("tmux");
        let source = R3Source {
            origin: R3Source::origin(pane, "claude".into(), "native".into(), path.clone()),
            file: file_id(&path),
            offset: 0,
            binding_watermark: None,
        };
        bound_in_log(channel, &source);
        let (id, key) = reserve_receipt(&old, channel, channel + 1, &source, FRAME, false).await;
        r3_keyed(&old, channel, &id, &key).await;
        writeln!(transcript, "{}", user("own", FRAME)).unwrap();
        stop_shared(old).await;
        writeln!(transcript, "{}\n{CLOSE}", answer("answer", "done")).unwrap();

        let shared = &f.host.shared;
        let namespace = format!("claude/{}", shared.token_hash);
        let active = ActivationRoot::activate(&authority, &root, &namespace).unwrap();
        assert!(
            shared
                .restart
                .native_channel_owners
                .set(ChannelOwners::new(active).unwrap().enable_clear())
                .is_ok()
        );
        let mailbox = shared.mailbox(cid);
        mailbox
            .v2_ensure_channel(&shared.queue_persistence_context(&shared.provider), cid)
            .await
            .unwrap();
        assert!(mailbox.try_snapshot().await.unwrap().holds_input());
        let request = f.ask("after-restart").await;
        assert_eq!(request["status"], "queued");
        assert!(Box::pin(recover(shared, cid)).await);
        assert!(!mailbox.try_snapshot().await.unwrap().holds_input());
        assert!(!f.advance().await);
        assert!(!f.advance().await);
        assert_eq!(f.ask("after-restart").await["turn_id"], request["turn_id"]);
        assert_eq!((f.clears().await, f.kept().await), (1, 0));
        let owner = mailbox
            .v2_request(|owner| owner.as_ref().unwrap().json())
            .await
            .unwrap();
        let accepted = owner["admission_binds"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|bind| bind["context"]["original"]["text"].as_str())
            .filter(|text| text.contains("handoff after-restart"))
            .count();
        assert_eq!(accepted, 1, "{owner}");
        f.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn new_session_keeps_the_handoff_when_the_channel_stays_unknown_pg() {
        if !api_child(concat!(
            module_path!(),
            "::new_session_keeps_the_handoff_when_the_channel_stays_unknown_pg"
        )) {
            return;
        }
        let mut f = Rotating::new(9_747_521, ProviderKind::Antigravity).await;
        let _unknown = TestConfirmation::new(f.channel);
        let answer = f.ask("rotate-unknown").await;
        assert_eq!(answer["status"], "queued", "{answer}");
        f.host.shared.restart.legacy_deferred_begin();
        assert!(f.advance().await);
        assert_eq!((f.clears().await, f.kept().await), (0, 1));
        f.elapse_minute();
        assert!(f.advance().await);
        let first = f.notices("rotate-unknown").await;
        assert_eq!(first.len(), 1);
        assert!(first[0].contains("준비"));
        f.host.shared.restart.legacy_deferred_rollback();
        assert!(f.advance().await);
        f.elapse_minute();
        assert!(!f.advance().await);
        assert!(!f.advance().await);
        assert_eq!((f.clears().await, f.kept().await), (0, 1));
        let notices =
            "SELECT COUNT(*) FROM message_outbox WHERE reason_code='session_rotation.kept'";
        assert_eq!(f.count(notices).await, 1);
        let previous = f.notices("rotate-unknown").await.len();
        assert_eq!(f.ask("rotate-unknown").await["status"], "queued");
        f.host.shared.restart.legacy_deferred_begin();
        assert!(f.advance().await);
        assert_eq!(f.notices("rotate-unknown").await.len(), previous);
        f.elapse_minute();
        assert!(f.advance().await);
        assert!(f.advance().await);
        let retried = f.notices("rotate-unknown").await;
        assert_eq!(retried.len(), previous + 1);
        assert_eq!(
            retried.iter().filter(|text| text.contains("준비")).count(),
            2
        );
        f.host.shared.restart.legacy_deferred_rollback();
        f.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_user_clear_discards_the_waiting_handoff_pg() {
        if !api_child(concat!(
            module_path!(),
            "::a_user_clear_discards_the_waiting_handoff_pg"
        )) {
            return;
        }
        let mut f = Rotating::new(9_747_531, ProviderKind::Claude).await;
        let _hosts = crate::config::session_hosts::force_for_test(
            Some("test-node"),
            &[(f.channel, "test-node")],
        );
        let kind = crate::services::tui_o::cutover::intake_route::provider_kind("claude").unwrap();
        let thread = ChannelId::new(f.channel + 1);
        let _admitted = admit_child_thread(ChannelId::new(f.channel), thread, kind);
        let _running = claim_kinded(&f.host.shared, f.channel, ActiveTurnKind::UserOrAgent).await;
        let answer = f.ask("rotate-discarded").await;
        assert_eq!(answer["status"], "queued", "{answer}");

        let clear = json!({"reason":"user asked", "provider":"claude"}).to_string();
        let uri = format!("/channels/{}/clear", f.channel);
        let forged = json!({"reason":"!clear","provider":"claude","discord_actor":"42"});
        let (status, refused) = post(&f.app, &uri, &forged.to_string()).await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(f.kept().await, 1);
        let (status, cleared) = post(&f.app, &uri, &clear).await;
        assert_eq!(status, StatusCode::OK, "{cleared}");
        assert!(!f.advance().await);
        let started = f.owner_input().await.contains("handoff rotate-discarded");
        assert_eq!((f.clears().await, f.kept().await, started), (0, 0, false));
        f.close().await;
    }
}

#[tokio::test]
async fn imessage_retry_on_new_owner_routes_missing_quote_to_personal_default_pg() {
    use super::channel::accept;
    use crate::db::imsg_reply::read_obligation;
    let env = crate::config::TestRuntimeRootGuard::with_env_lock();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    crate::db::agents::insert_agent_channels_for_tests(&pool, "personal", Some("701"), None).await;
    let broadcast_tx = crate::eventbus::new_broadcast();
    let mut state = super::AppState {
        pg_pool: Some(pool.clone()),
        config: Default::default(),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: None,
        cluster_instance_id: Some("first".into()),
    };
    let cfg = json!({"people":[{"id":7,"target":{"agent":"personal","provider":"claude","channel_id":"701"}}]});
    let mut event = json!({"guid":"quoted","person":7,"text":"","target":{
        "agent":"gone","provider":"claude","channel_id":"702"}});
    {
        let _role = env.set_value("ADK_IMESSAGE_CHANNEL", "owner");
        assert!(accept(&state, &cfg, &event).await.is_none());
        assert!(read_obligation(&pool, "quoted").await.unwrap().is_none());
        state.cluster_instance_id = Some("second".into());
        state.health_registry = Some(Arc::new(
            crate::services::chat::outbound::registry::new_registry(),
        ));
        accept(&state, &cfg, &event).await.unwrap();
        accept(&state, &cfg, &event).await.unwrap();
        let row = read_obligation(&pool, "quoted").await.unwrap().unwrap();
        assert_eq!(row.channel_id, "701");
        assert_eq!(row.agent_id, "personal");
        event["text"] = json!("changed");
        assert!(accept(&state, &cfg, &event).await.is_none());
    }
    drop(state);
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn imessage_deleted_thread_retries_only_unverified_reads_pg() {
    use super::channel::accept;
    use crate::db::imsg_reply::read_obligation;
    use crate::services::chat::status::{register_inject_runtime, test_support};
    let env = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _role = env.set_value("ADK_IMESSAGE_CHANNEL", "owner");
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    crate::db::agents::insert_agent_channels_for_tests(&pool, "personal", Some("701"), None).await;
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    let shared = register_inject_runtime(&registry, &[701], Some(pool.clone())).await;
    let broadcast_tx = crate::eventbus::new_broadcast();
    let state = super::AppState {
        pg_pool: Some(pool.clone()),
        config: Default::default(),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: Some(registry),
        cluster_instance_id: Some("local".into()),
    };
    let cfg = json!({"people":[{"id":7,"target":{"agent":"personal","provider":"claude","channel_id":"701"}}]});
    let event = json!({"guid":"deleted-thread","person":7,"text":"","target":{
        "agent":"personal","provider":"claude","channel_id":"702"}});
    assert!(accept(&state, &cfg, &event).await.is_none());
    assert!(
        read_obligation(&pool, "deleted-thread")
            .await
            .unwrap()
            .is_none()
    );
    let _gateway = test_support::gateway_ready_for_tests(&shared, &[702]).await;
    accept(&state, &cfg, &event).await.unwrap();
    let row = read_obligation(&pool, "deleted-thread")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.channel_id, "701");
    let changed = json!({"guid":"changed","person":7,"text":"","target":{
        "agent":"personal","provider":"codex","channel_id":"701"}});
    accept(&state, &cfg, &changed).await.unwrap();
    let row = read_obligation(&pool, "changed").await.unwrap().unwrap();
    assert_eq!(
        row.admission_result.unwrap()["target"]["provider"],
        "claude"
    );
    for id in ["deleted-thread", "withdrawn"] {
        let withdrawal = json!({"guid":id,"person":7,"retracted":true});
        accept(&state, &cfg, &withdrawal).await.unwrap();
    }
    assert!(read_obligation(&pool, "withdrawn").await.unwrap().is_none());
    drop(state);
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn imessage_retry_can_move_after_full_queue_rejection_pg() {
    use super::channel::accept;
    use crate::db::imsg_reply::read_obligation;
    use crate::domain::ids::ChannelId;
    use crate::services::chat::status::{hold_busy_channel, queue_texts, register_inject_runtime};
    use crate::services::turn_orchestrator::test_support::queue_item;
    let env = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _role = env.set_value("ADK_IMESSAGE_CHANNEL", "owner");
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 7_896_972;
    let id = ChannelId::new(channel);
    crate::db::agents::insert_agent_channels_for_tests(
        &pool,
        "personal",
        Some(&channel.to_string()),
        None,
    )
    .await;
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    let shared = register_inject_runtime(&registry, &[channel], Some(pool.clone())).await;
    let _busy = hold_busy_channel(&shared, channel).await;
    let generation = crate::services::chat::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "1").unwrap();
    let mailbox = shared.mailbox(id);
    mailbox
        .v2_ensure_channel(&shared.queue_persistence_context(&ProviderKind::Claude), id)
        .await
        .unwrap();
    for i in 1..=30 {
        let item = queue_item(
            channel,
            8_000_000_000_000_000_000 + i,
            200,
            1,
            format!("queued {i}"),
        );
        mailbox
            .v2_admit_ticket(item, format!("fixture-{i}"))
            .await
            .unwrap();
    }
    let broadcast_tx = crate::eventbus::new_broadcast();
    let mut state = super::AppState {
        pg_pool: Some(pool.clone()),
        config: Default::default(),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: Some(registry),
        cluster_instance_id: Some("first".into()),
    };
    let cfg = json!({"people":[{"id":200,"target":{"agent":"personal","provider":"claude","channel_id":channel.to_string()}}]});
    let event = json!({"guid":"retry-full","person":200,"text":"retry once","target":null});
    assert!(accept(&state, &cfg, &event).await.is_none());
    assert!(
        read_obligation(&pool, "retry-full")
            .await
            .unwrap()
            .is_none()
    );
    mailbox
        .v2_request(|slot| slot.as_mut().unwrap().clear_waiting().map(drop))
        .await
        .unwrap();
    state.cluster_instance_id = Some("second".into());
    accept(&state, &cfg, &event).await.unwrap();
    accept(&state, &cfg, &event).await.unwrap();
    assert_eq!(queue_texts(&shared, channel).await, ["retry once"]);
    drop(state);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn sessions_show_the_latest_model_reported_for_a_codex_turn_pg() {
    use crate::domain::ids::ChannelId;
    use crate::server::routes::{api_transport_tests::pg_route_state, domains};
    use crate::services::chat::{adk_session, local_api::with_scoped_for_tests};

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let state = pg_route_state(pool.clone(), None);
    let app = domains::runtime::router(state.clone()).with_state(state);
    let api = axum::Router::new()
        .nest("/api", app.clone())
        .into_make_service_with_connect_info::<std::net::SocketAddr>();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
    let provider = ProviderKind::Codex;
    let token_hash = "discord_0123456789abcdef";
    let channel_id = ChannelId::new(7_583_281);
    let logical = provider.build_tmux_session_name(&channel_id.to_string());
    let key = adk_session::build_namespaced_session_key(token_hash, &provider, &logical);
    for model in ["gpt-5.4", "gpt-5.5"] {
        let report = adk_session::TurnStatus {
            token_hash,
            channel_id,
            session_key: Some(&key),
            name: None,
            model: Some(model),
            status: "working",
            provider: &provider,
            session_info: None,
            tokens: None,
            cwd: None,
            thread_channel_id: None,
            agent_id: None,
            marker: adk_session::TurnMarker::Status,
        };
        with_scoped_for_tests(port, Some(pool.clone()), report.post()).await;
        let (status, body) = get(&app, "/sessions").await;
        assert_eq!(status, StatusCode::OK);
        let sessions = body["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0]["session_key"], key);
        assert_eq!(sessions[0]["model"], model);
    }
    server.abort();
    drop(app);
    pool.close().await;
    db.drop().await;
}
