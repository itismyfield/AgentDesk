use super::*;
use crate::services::discord::DiscordSession;
use crate::services::provider::ProviderKind;
use poise::serenity_prelude::ChannelId;

#[tokio::test]
async fn status_shows_complete_session_cwd_and_missing_transcript() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = ChannelId::new(648_501);
    let sid = "session-with-more-than-twenty-four-characters";
    let cwd = dirs::home_dir()
        .unwrap()
        .join("status-test-workspace")
        .display()
        .to_string();
    shared.core.lock().await.sessions.insert(
        channel,
        DiscordSession {
            session_id: Some(sid.into()),
            memento_context_loaded: false,
            selector_generation: 0,
            memento_reflected: false,
            current_path: Some(cwd.clone()),
            history: Vec::new(),
            pending_uploads: Vec::new(),
            cleared: false,
            channel_id: Some(channel.get()),
            channel_name: None,
            category_name: None,
            last_active: tokio::time::Instant::now(),
            worktree: None,
            born_generation: shared.restart.current_generation,
        },
    );
    let text = build_status_report(&shared, &ProviderKind::Claude, channel).await;
    assert!(text.contains(&format!("session_id: `{sid}`")), "{text}");
    assert!(!text.contains("inflight"));
    assert!(text.contains(&format!("cwd: `{cwd}`")), "{text}");
    assert!(text.contains("transcript: `없음`"), "{text}");
    assert!(text.contains("- pane: `unknown`"), "{text}");
}

#[cfg(unix)]
#[tokio::test]
async fn status_uses_the_bound_runtime_session_and_transcript() {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::tui_prompt_dedupe::{
        TuiRuntimeBinding, register_launched_tmux_runtime_binding,
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = ChannelId::new(648_504);
    let name = "status-runtime-binding";
    crate::services::discord::host_defer_gate::tests::map_channel(&shared, channel, name).await;
    shared
        .core
        .lock()
        .await
        .sessions
        .get_mut(&channel)
        .unwrap()
        .session_id = Some("old-cache".into());
    let tmux = ProviderKind::Claude.build_tmux_session_name(name);
    let root = tempfile::tempdir().unwrap();
    let transcript = root.path().join("bound.jsonl");
    std::fs::write(&transcript, "").unwrap();
    register_launched_tmux_runtime_binding(
        &tmux,
        TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: transcript.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some("live-bound-session-with-a-complete-identifier".into()),
            last_offset: 0,
            relay_last_offset: None,
        },
    );
    let text = build_status_report(&shared, &ProviderKind::Claude, channel).await;
    assert!(
        text.contains("session_id: `live-bound-session-with-a-complete-identifier`"),
        "{text}"
    );
    assert!(text.contains("transcript: `있음`"), "{text}");
    assert!(text.contains(&transcript.display().to_string()));
}

#[cfg(unix)]
#[tokio::test]
async fn status_never_probes_tmux_by_name_without_a_stored_execution_pg() {
    use crate::services::discord::Data;
    use crate::services::discord::admin_host_guard::tests::Recorder;
    use crate::services::discord::host_defer_gate::tests::{ScriptedTmux, map_channel, postgres};
    use crate::services::discord::host_teardown_fixture_test_host::shared_on;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::install();
    let (db, pool) = postgres().await;
    let shared = shared_on(&pool).await;
    shared.settings.write().await.owner_user_id = Some(1);
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(1_479_671_303_930_000_001);
    let channel_name = "status-no-execution";
    map_channel(&shared, channel, channel_name).await;
    tmux.live(&provider.build_tmux_session_name(channel_name));
    tmux.cwd(std::path::Path::new("/live-tmux-workspace"));
    let api = Recorder::start().await;
    let data = Data {
        shared,
        token: "status-test".into(),
        provider,
    };
    tmux.take_calls();
    let status = deferred_report(&api, &data, channel, false, false).await;
    assert!(
        status.contains("- 실행 노드: `실행 중인 세션 없음`"),
        "{status}"
    );
    assert!(!status.contains("unsupported-host"), "{status}");
    assert!(status.contains("- cwd: `없음`"), "{status}");
    assert_eq!(tmux.take_calls(), Vec::<String>::new());
    let health = build_health_report(&data.shared, &data.provider, channel).await;
    assert!(health.contains("- pane: `unsupported-host`"), "{health}");
    assert_eq!(tmux.take_calls(), Vec::<String>::new());
    db.drop().await;
}

#[cfg(unix)]
async fn deferred_report(
    api: &crate::services::discord::admin_host_guard::tests::Recorder,
    data: &crate::services::discord::Data,
    channel: ChannelId,
    via_skill: bool,
    health: bool,
) -> String {
    use crate::services::discord::commands::cancel_backstop_tests::invoke_real_slash_action_with_options;
    use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
    use poise::serenity_prelude::UserId;
    use serde_json::{Value, json};

    let (_, gateway_url, gateway) =
        discord_mock::start(discord_mock::DiscordMockState::new()).await;
    let ctx =
        discord_mock::serenity_context(format!("http://127.0.0.1:{}", api.port), gateway_url).await;
    let report = if health { "health" } else { "status" };
    let (command, name, options) = if via_skill {
        (
            super::super::skill::cmd_skill(),
            "skill",
            json!([{"name":"skill","type":3,"value":report}]),
        )
    } else {
        (
            if health { cmd_health() } else { cmd_status() },
            report,
            json!([]),
        )
    };
    assert!(
        invoke_real_slash_action_with_options(
            &ctx,
            data,
            channel,
            UserId::new(1),
            command,
            name,
            options,
        )
        .await
    );
    gateway.abort();
    let calls = api.take();
    let mut responses = calls
        .iter()
        .filter(|call| call.contains("/callback ") || call.contains("/webhooks/"));
    let ack = responses.next().expect("interaction callback");
    let (_, body) = ack.split_once("/callback ").expect("initial response");
    assert_eq!(
        serde_json::from_str::<Value>(body).unwrap()["type"],
        5,
        "{calls:?}"
    );
    if !health && !via_skill {
        let ack: Value = serde_json::from_str(body).unwrap();
        assert_eq!(ack["data"]["flags"].as_u64().unwrap_or_default() & 64, 0);
    }
    let followup = responses.next().expect("status followup");
    assert!(followup.contains("/webhooks/"), "{calls:?}");
    let body = followup.splitn(3, ' ').nth(2).unwrap();
    serde_json::from_str::<Value>(body).unwrap()["content"]
        .as_str()
        .expect("status text")
        .to_owned()
}

#[cfg(unix)]
#[tokio::test]
async fn reports_after_a_restart_show_the_stored_session_of_the_thread_pg() {
    use crate::db::dispatched_session_canonical_identity::{
        CanonicalSessionIdentity, SessionIdentityKind, upsert_hook_session_with_identity_pg,
    };
    use crate::services::discord::adk_session::build_namespaced_session_key;
    use crate::services::discord::host_defer_gate::tests::postgres;
    use crate::services::discord::host_teardown_fixture_test_host::shared_on;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool) = postgres().await;
    let shared = shared_on(&pool).await;
    let (parent, thread) = (1_479_671_303_940_000_001, 1_479_671_303_940_000_002);
    for provider in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ] {
        let mut keys = Vec::new();
        for (id, name, cwd) in [
            (parent, "status-home".to_owned(), "/stored/parent"),
            (thread, format!("status-home-t{thread}"), "/stored/thread"),
        ] {
            let name = provider.build_tmux_session_name(&name);
            let key = build_namespaced_session_key(&shared.token_hash, &provider, &name);
            let channel_id = id.to_string();
            let params = crate::db::dispatched_sessions::HookSessionUpsert {
                session_key: &key,
                instance_id: Some(if id == thread { "node-b" } else { "node-a" }),
                agent_id: None,
                provider: provider.as_str(),
                status: "idle",
                session_info: None,
                model: None,
                tokens: None,
                cwd: Some(cwd),
                thread_channel_id: None,
                channel_id: Some(&channel_id),
                claude_session_id: None,
                raw_provider_session_id: None,
                turn_start_nonce: None,
                dispatched_origin: false,
            };
            let identity = CanonicalSessionIdentity {
                kind: SessionIdentityKind::DiscordChannel,
                discord_token_hash: &shared.token_hash,
                channel_id: &channel_id,
            };
            upsert_hook_session_with_identity_pg(&pool, params, Some(identity))
                .await
                .unwrap();
            keys.push(key);
        }
        let channel = ChannelId::new(thread);
        let status = build_status_report(&shared, &provider, channel).await;
        let health = build_health_report(&shared, &provider, channel).await;
        let parent_status = build_status_report(&shared, &provider, ChannelId::new(parent)).await;
        assert!(
            parent_status.contains("- 실행 노드: `node-a`"),
            "{parent_status}"
        );
        assert!(status.contains("- 실행 노드: `node-b`"), "{status}");
        assert!(status.contains("- cwd: `/stored/thread`"), "{status}");
        for report in [status, health] {
            let key = crate::services::discord::formatting::truncate_str(&keys[1], 96);
            assert!(
                report.contains(&format!("- session_key: `{key}`")),
                "{report}"
            );
            assert!(report.contains("- state: `idle`"), "{report}");
            assert!(!report.contains("/stored/parent"), "{report}");
            let terminal = provider != ProviderKind::Antigravity;
            assert_eq!(report.contains("- pane: "), terminal, "{report}");
        }
    }
    db.drop().await;
}
