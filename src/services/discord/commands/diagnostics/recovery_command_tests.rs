use super::*;
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::chat::DiscordSession;
#[cfg(unix)]
use crate::services::chat::test_fixtures::CommandPanel;

const SESSION_ID: &str = "세션 번호(session_id)";
const CWD: &str = "작업 폴더(cwd)";

fn detail<'a>(report: &'a str, field: &str) -> &'a str {
    let label = format!("- {field}: ");
    report
        .lines()
        .find_map(|line| line.strip_prefix(&label))
        .unwrap_or_else(|| panic!("missing {field} in {report}"))
}

#[tokio::test]
async fn status_keeps_the_open_conversation_when_auto_is_enabled_pg() -> anyhow::Result<()> {
    use crate::db::agents::{insert_agent_channels_for_tests, set_auto_channel_mode};
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = crate::services::chat::host_teardown_fixture_test_host::shared_on(&pool).await;
    let channel = ChannelId::new(648_502);
    insert_agent_channels_for_tests(&pool, "status-auto", Some(&channel.to_string()), None).await;
    let mut session = DiscordSession::new(channel);
    session.session_id = Some("open-conversation".into());
    shared.core.lock().await.sessions.insert(channel, session);
    shared
        .overrides
        .model_overrides
        .insert(channel, "opus".into());
    shared
        .settings
        .write()
        .await
        .channel_effort_levels
        .insert(channel.to_string(), "high".into());

    set_auto_channel_mode(&pool, channel.get(), channel.get(), true).await?;
    let (summary, details) = build_status_report(&shared, &ProviderKind::Claude, channel).await;
    assert_eq!(detail(&details, SESSION_ID), "`open-conversation`");
    for line in [
        summary.environment.lines().next().unwrap(),
        detail(&details, "AI"),
    ] {
        assert!(line.to_ascii_lowercase().contains("opus"), "{line}");
        assert!(
            line.contains("high") && line.contains("다음 새 대화부터 오토"),
            "{line}"
        );
    }
    pool.close().await;
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn status_shows_complete_session_cwd_and_missing_transcript() {
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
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
    let (_, text) = build_status_report(&shared, &ProviderKind::Claude, channel).await;
    assert_eq!(detail(&text, SESSION_ID), format!("`{sid}`"));
    assert!(!text.contains("inflight"));
    assert_eq!(detail(&text, CWD), format!("`{cwd}`"));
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
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    let channel = ChannelId::new(648_504);
    let name = "status-runtime-binding";
    crate::services::chat::host_defer_gate::tests::map_channel(&shared, channel, name).await;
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
    let (_, text) = build_status_report(&shared, &ProviderKind::Claude, channel).await;
    assert_eq!(
        detail(&text, SESSION_ID),
        "`live-bound-session-with-a-complete-identifier`"
    );
    assert!(text.contains("transcript: `있음`"), "{text}");
    assert!(text.contains(&transcript.display().to_string()));
}

#[cfg(unix)]
pub async fn status_never_probes_tmux_by_name_without_a_stored_execution_pg(
    handle_panel: CommandPanel,
) {
    use crate::services::chat::Data;
    use crate::services::chat::host_defer_gate::tests::{map_channel, postgres};
    use crate::services::chat::host_teardown_fixture_test_host::shared_on;
    use crate::services::chat::test_fixtures::recorder::Recorder;

    let (db, pool) = postgres().await;
    let shared = shared_on(&pool).await;
    shared.settings.write().await.owner_user_id = Some(1);
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(1_479_671_303_930_000_001);
    let channel_name = "status-no-execution";
    map_channel(&shared, channel, channel_name).await;
    let api = Recorder::start().await;
    let data = Data {
        shared,
        token: "status-test".into(),
        provider,
    };
    let status = deferred_report(&api, &data, channel, "status", handle_panel).await;
    for field in ["채널 상태", "쉬는 중", "실행 컴퓨터", "자세히"] {
        assert!(status.contains(field), "{status}");
    }
    for hidden in [
        "namespace",
        "session_id",
        "cwd",
        "Channel Status",
        "pane:",
        "session_key",
    ] {
        assert!(!status.contains(hidden), "{status}");
    }
    let (_, details) = build_status_report(&data.shared, &data.provider, channel).await;
    assert!(
        details.contains("- 실행 노드: `실행 중인 세션이 없어요.`"),
        "{details}"
    );
    assert!(!details.contains("unsupported-host"), "{details}");
    assert_eq!(detail(&details, CWD), "`없음`");
    let health = build_health_report(&data.shared, &data.provider).await;
    assert!(!health.contains("- pane:"), "{health}");
    db.drop().await;
}

#[cfg(unix)]
async fn deferred_report(
    api: &crate::services::chat::test_fixtures::recorder::Recorder,
    data: &crate::services::chat::Data,
    channel: ChannelId,
    name: &str,
    handle_panel: CommandPanel,
) -> String {
    use crate::domain::ids::UserId;
    use crate::services::chat::actions::cancel_backstop_tests::invoke_real_slash_action_with_options;
    use crate::services::chat::terminal::relay_e2e::discord_mock;
    use serde_json::{Value, json};

    let (_, gateway_url, gateway) =
        discord_mock::start(discord_mock::DiscordMockState::new()).await;
    let ctx =
        discord_mock::serenity_context(format!("http://127.0.0.1:{}", api.port), gateway_url).await;
    let command = match name {
        "node" => super::super::node::cmd_node(),
        _ => cmd_status(),
    };
    assert!(
        invoke_real_slash_action_with_options(
            &ctx,
            data,
            channel,
            UserId::new(1),
            command,
            name,
            json!([]),
        )
        .await
    );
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
    if name == "status" {
        let ack: Value = serde_json::from_str(body).unwrap();
        assert_eq!(ack["data"]["flags"].as_u64().unwrap_or_default() & 64, 0);
    }
    let followup = responses.next_back().expect("report response");
    assert!(followup.contains("/webhooks/"), "{calls:?}");
    let body = followup.splitn(3, ' ').nth(2).unwrap();
    if name == "status" {
        let card: Value = serde_json::from_str(body).unwrap();
        let parts = card["components"][0]["components"].as_array().unwrap();
        let fold = parts.iter().find(|part| part["type"] == 24).unwrap();
        assert_eq!(fold["items"][0]["expanded"], false);
        let front = parts[0]["content"].as_str().unwrap();
        assert!(front.contains("**쉬는 중**\n실행 컴퓨터 없음\n"), "{front}");
        let body = fold["items"][0]["components"][0]["content"]
            .as_str()
            .unwrap();
        assert!(!body.contains("실행 컴퓨터"));
        for field in ["AI ", "작업 폴더"] {
            assert!(body.contains(field) && !front.contains(field));
        }
        let button = &parts.iter().find(|part| part["type"] == 1).unwrap()["components"][0];
        for (user, id) in [(2, 900001), (1, 900002), (1, 900001)] {
            let mut message = discord_mock::user_message(id, "");
            message.channel_id = ids::sdk_channel(channel);
            let mut actor = message.author.clone();
            actor.id = poise::serenity_prelude::UserId::new(user);
            let click = serde_json::from_value(json!({
                "id":"940487400000042","application_id":"940487400000003",
                "data":{"custom_id":button["custom_id"],"component_type":2},
                "guild_id":message.guild_id, "channel_id":channel.to_string(),
                "token":"test-token","version":1,"message":message,"locale":"ko",
                "entitlements":[],"attachment_size_limit":10485760,"user":actor
            }))
            .unwrap();
            handle_panel(&ctx, &click, data, "status").await.unwrap();
            let calls = api.take();
            let payload = calls
                .iter()
                .find_map(|c| c.split_once("/callback "))
                .unwrap()
                .1;
            let answer: Value = serde_json::from_str(payload).unwrap();
            let private = &answer["data"];
            assert_ne!(private["flags"].as_u64().unwrap() & 64, 0);
            let text = private["content"].as_str().unwrap();
            if user != 1 || id != 900001 {
                for private in ["namespace", "session_id", "cwd"] {
                    assert!(!text.contains(private), "{text}");
                }
            } else {
                for field in [CWD, SESSION_ID] {
                    assert!(!detail(text, field).is_empty(), "{text}");
                }
                for field in [
                    "provider:",
                    "실행 노드:",
                    "namespace:",
                    "state:",
                    "transcript:",
                    "raw_provider_session_id:",
                    "session_key:",
                    "pane:",
                    "owner:",
                    "interventions",
                    "uploads",
                    "items",
                    "cleared",
                ] {
                    assert!(text.contains(field), "{field}: {text}");
                }
            }
        }
    }
    gateway.abort();
    body.to_owned()
}

#[cfg(unix)]
pub async fn thread_node_reports_execution_and_keeps_the_same_text_when_cards_fail(
    handle_panel: CommandPanel,
) {
    use crate::services::chat::discord_fixture::make_shared_data_for_tests;
    use crate::services::chat::{Data, test_fixtures::recorder::Recorder};
    let data = Data {
        shared: make_shared_data_for_tests(),
        token: "test".into(),
        provider: ProviderKind::Codex,
    };
    data.shared.settings.write().await.owner_user_id = Some(1);
    let thread = ChannelId::new(1479671303940000008);
    crate::services::channel_roles::config_projection::remember_thread_parent(
        thread,
        ChannelId::new(1479671303940000007),
    );
    let card = deferred_report(
        &Recorder::start().await,
        &data,
        thread,
        "node",
        handle_panel,
    )
    .await;
    let refused = Recorder::start_with_status(std::sync::Arc::new(|method, _| {
        (method.as_str() == "PATCH").then(|| {
            (
                axum::http::StatusCode::BAD_REQUEST,
                serde_json::json!({"code":50035,"message":"Invalid Form Body"}),
            )
        })
    }))
    .await;
    let plain = deferred_report(&refused, &data, thread, "node", handle_panel).await;
    let card: serde_json::Value = serde_json::from_str(&card).unwrap();
    let plain: serde_json::Value = serde_json::from_str(&plain).unwrap();
    let front = card["components"][0]["components"][0]["content"]
        .as_str()
        .unwrap();
    for text in [front, plain["content"].as_str().unwrap()] {
        assert!(
            text.contains("실행 컴퓨터")
                && text.contains("확인 불가")
                && text.contains("부모 채널"),
            "{text}"
        );
        assert!(
            !text.contains("fallback")
                && !text.contains("labels:")
                && !text.contains("147967130394")
        );
    }
    assert!(!card.to_string().contains("node-picker"));
}

#[cfg(unix)]
#[tokio::test]
async fn reports_after_a_restart_show_the_stored_session_of_the_thread_pg() {
    use crate::db::dispatched_session_canonical_identity::{
        CanonicalSessionIdentity, SessionIdentityKind, upsert_hook_session_with_identity_pg,
    };
    use crate::services::chat::adk_session::build_namespaced_session_key;
    use crate::services::chat::host_defer_gate::tests::postgres;
    use crate::services::chat::host_teardown_fixture_test_host::shared_on;
    let (db, pool) = postgres().await;
    let shared = shared_on(&pool).await;
    let mut cfg = crate::config::Config::default();
    cfg.cluster.instance_id = Some("node-a".into());
    crate::services::cluster::node_registry::register_boot_for_tests(
        &pool,
        &cfg,
        crate::config::ClusterRole::Runner,
    )
    .await
    .unwrap();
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
                status: if id == thread { "idle" } else { "turn_active" },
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
        let (thread_front, status) = build_status_report(&shared, &provider, channel).await;
        let health = build_health_report(&shared, &provider).await;
        let (front, parent_status) =
            build_status_report(&shared, &provider, ChannelId::new(parent)).await;
        assert!(
            front.state.contains("작업 진행 중") && front.state.contains("대기 중인 글 확인 불가")
        );
        assert!(
            parent_status.contains("- 실행 노드: `node-a`"),
            "{parent_status}"
        );
        for field in ["owner", "queue", "history", SESSION_ID] {
            let value = detail(&parent_status, field);
            assert!(value.contains("확인 불가"), "{field}: {value}");
        }
        assert!(
            thread_front.state.contains("대기 중인 글 확인 불가"),
            "{}",
            thread_front.state
        );
        assert!(status.contains("- 실행 노드: `node-b`"), "{status}");
        assert_eq!(detail(&status, CWD), "`/stored/thread`");
        assert!(!health.contains("session_key") && !health.contains("/stored/"));
        {
            let report = status;
            let key = &keys[1];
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
