use super::*;
use crate::services::discord::DiscordSession;
use crate::services::discord::inflight::{InflightTurnState, save_inflight_state_create_new};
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
    assert!(text.contains(&format!("cwd: `{cwd}`")), "{text}");
    assert!(text.contains("transcript: `없음`"), "{text}");
    assert!(text.contains("- tmux: `unknown`"), "{text}");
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

#[tokio::test]
async fn inflight_report_truncates_session_id_at_utf8_boundary() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;

    for (channel_id, session_id, expected_id) in [
        (
            648_505,
            "12345678901234567890한글",
            "12345678901234567890한...",
        ),
        (
            648_506,
            "123456789012345678901234",
            "123456789012345678901234",
        ),
        (
            648_507,
            "1234567890123456789012345",
            "123456789012345678901234...",
        ),
    ] {
        let state = InflightTurnState::new(
            provider.clone(),
            channel_id,
            Some("session-id-test".into()),
            1,
            2,
            3,
            "saved prompt".into(),
            Some(session_id.into()),
            None,
            None,
            None,
            42,
        );
        save_inflight_state_create_new(&state).expect("save inflight turn");

        let text = build_inflight_report(&shared, &provider, ChannelId::new(channel_id)).await;
        for line in [
            "- this channel: `saved`",
            "- offset: `42`",
            &format!("- session_id: `{expected_id}`"),
            "- placeholder_msg: `3`",
            "- user_text: `saved prompt`",
        ] {
            assert!(text.lines().any(|actual| actual == line), "{text}");
        }
        assert!(
            text.contains(&format!("- `session-id-test` (`{channel_id}`)")),
            "{text}"
        );
    }
}

/// A Herdr server whose session snapshot lists `pane-1`, or that cannot be reached.
#[cfg(unix)]
struct PaneSnapshot {
    reachable: bool,
    cwd: Option<&'static str>,
}

#[cfg(unix)]
impl PaneSnapshot {
    fn install(self) -> crate::services::session_host::herdr_registry::ForcedRegistry {
        use crate::services::session_host::{HerdrEndpoint, HerdrRegistry, herdr_registry};
        let socket = std::path::Path::new("/adk/herdr.sock");
        let endpoint =
            HerdrEndpoint::new_for_test("test-node", "herdr.default", socket, "agentdesk");
        let registry = HerdrRegistry::with_transport(endpoint.unwrap(), std::sync::Arc::new(self));
        herdr_registry::force_for_test(registry)
    }
}

#[cfg(unix)]
impl crate::services::session_host::herdr::contract::HerdrTransport for PaneSnapshot {
    fn call(
        &self,
        call: &crate::services::session_host::herdr::model::HerdrCall,
    ) -> (
        crate::services::session_host::herdr::contract::HerdrOutcome,
        crate::services::session_host::herdr::contract::Witnessed,
    ) {
        use crate::services::session_host::ServerWitness;
        use crate::services::session_host::herdr::contract::HerdrTransportError;
        use crate::services::session_host::herdr::model::{
            HERDR_PROTOCOL, HerdrPane, HerdrReply, HerdrRequest, HerdrResult, HerdrSnapshot,
        };
        if !self.reachable {
            let lost = HerdrTransportError::NotSent("socket unreachable".into());
            return (Err(lost), Ok(ServerWitness::for_test(8)));
        }
        let pane = HerdrPane {
            pane_id: "pane-1".into(),
            workspace_id: "w1".into(),
            tab_id: "t1".into(),
            revision: 1,
            cwd: None,
            foreground_cwd: None,
            agent_status: None,
        };
        let result = match &call.request {
            HerdrRequest::SessionSnapshot {} => HerdrResult::SessionSnapshot {
                snapshot: HerdrSnapshot {
                    protocol: HERDR_PROTOCOL,
                    version: "0.9.3".into(),
                    workspaces: None,
                    panes: vec![pane],
                },
            },
            HerdrRequest::PaneGet { pane_id } => {
                assert_eq!(pane_id, &pane.pane_id);
                let Some(cwd) = self.cwd else {
                    let lost = HerdrTransportError::NotSent("pane unavailable".into());
                    return (Err(lost), Ok(ServerWitness::for_test(8)));
                };
                HerdrResult::PaneInfo {
                    pane: HerdrPane {
                        foreground_cwd: Some(cwd.into()),
                        ..pane
                    },
                }
            }
            other => panic!("unexpected diagnostic request: {other:?}"),
        };
        let reply = HerdrReply {
            id: call.id.clone(),
            body: Ok(result),
        };
        (Ok(reply), Ok(ServerWitness::for_test(8)))
    }

    fn call_with_witness(
        &self,
        _: &crate::services::session_host::herdr::model::HerdrCall,
        _: &crate::services::session_host::ServerWitness,
    ) -> crate::services::session_host::herdr::contract::HerdrOutcome {
        panic!("a diagnostic report never mutates a pane")
    }
}

// A bound Herdr pane reads its own state in /status and /health, never `unsupported-host`; an
// unanswered probe never reads `missing`, and no tmux command runs.
#[cfg(unix)]
#[tokio::test]
async fn diagnostic_reports_show_herdr_presence_pg() {
    use crate::services::discord::host_defer_gate::tests::{
        Case, ScriptedTmux, map_channel, postgres,
    };
    use crate::services::discord::host_teardown_fixture_test_host::shared_on;
    use crate::services::discord::host_teardown_gate::test_support::{Stored, channel_key};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::install();
    let (db, pool) = postgres().await;
    let shared = shared_on(&pool).await;
    let provider = ProviderKind::Claude;
    for (n, (reachable, expected)) in [(true, "`alive`"), (false, "`probe-failed`")]
        .into_iter()
        .enumerate()
    {
        let channel = ChannelId::new(1_479_671_302_387_081_000 + n as u64);
        let channel_name = format!("i8128-report-{n}");
        let name = provider.build_tmux_session_name(&channel_name);
        map_channel(&shared, channel, &channel_name).await;
        Case::Stored(Stored::Hosted)
            .seed(&pool, &channel_key(&shared, &name), &name, channel.get())
            .await;
        let _registry = PaneSnapshot {
            reachable,
            cwd: None,
        }
        .install();
        tmux.take_calls();
        let status = build_status_report(&shared, &provider, channel).await;
        let health = build_health_report(&shared, &provider, channel).await;
        for report in [&status, &health] {
            assert!(report.contains(expected), "{reachable}: {report}");
            for wrong in ["`missing`", "`unsupported-host`"] {
                assert!(!report.contains(wrong), "{reachable}: {report}");
            }
        }
        assert_eq!(tmux.take_calls(), Vec::<String>::new(), "{reachable}");
    }
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn health_never_probes_tmux_by_name_without_a_stored_execution_pg() {
    use crate::services::discord::host_defer_gate::tests::{ScriptedTmux, map_channel, postgres};
    use crate::services::discord::host_teardown_fixture_test_host::shared_on;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::install();
    let (db, pool) = postgres().await;
    let shared = shared_on(&pool).await;
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(1_479_671_302_387_087_090);
    let channel_name = "i8709-health-no-execution";
    map_channel(&shared, channel, channel_name).await;
    tmux.live(&provider.build_tmux_session_name(channel_name));
    tmux.take_calls();
    let health = build_health_report(&shared, &provider, channel).await;
    assert!(health.contains("- tmux: `unsupported-host`"), "{health}");
    assert_eq!(tmux.take_calls(), Vec::<String>::new());
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn status_never_probes_tmux_by_name_without_a_stored_execution_pg() {
    use crate::services::discord::Data;
    use crate::services::discord::admin_host_guard::tests::Recorder;
    use crate::services::discord::commands::cancel_backstop_tests::invoke_real_slash_action;
    use crate::services::discord::host_defer_gate::tests::{ScriptedTmux, map_channel, postgres};
    use crate::services::discord::host_teardown_fixture_test_host::shared_on;
    use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
    use poise::serenity_prelude::UserId;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::install();
    let (db, pool) = postgres().await;
    let shared = shared_on(&pool).await;
    shared.settings.write().await.owner_user_id = Some(1);
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(1_479_671_302_387_087_091);
    let channel_name = "status-no-execution";
    map_channel(&shared, channel, channel_name).await;
    tmux.live(&provider.build_tmux_session_name(channel_name));
    tmux.cwd(std::path::Path::new("/live-tmux-workspace"));
    let api = Recorder::start().await;
    let (_, gateway_url, gateway) =
        discord_mock::start(discord_mock::DiscordMockState::new()).await;
    let ctx =
        discord_mock::serenity_context(format!("http://127.0.0.1:{}", api.port), gateway_url).await;
    let data = Data {
        shared,
        token: "status-test".into(),
        provider,
    };
    tmux.take_calls();
    assert!(
        invoke_real_slash_action(&ctx, &data, channel, UserId::new(1), cmd_status(), "status")
            .await
    );
    let reply: serde_json::Value = api
        .take()
        .iter()
        .find_map(|call| call.split_once("/callback "))
        .map(|(_, body)| serde_json::from_str(body).unwrap())
        .expect("status interaction response");
    let status = reply["data"]["content"].as_str().expect("status text");
    assert!(status.contains("- tmux: `unsupported-host`"), "{status}");
    assert!(status.contains("- cwd: `없음`"), "{status}");
    assert_eq!(tmux.take_calls(), Vec::<String>::new());
    gateway.abort();
    db.drop().await;
}

#[cfg(unix)]
async fn stored_status_data(
    pool: &sqlx::PgPool,
    channel: ChannelId,
) -> crate::services::discord::Data {
    use crate::services::discord::host_defer_gate::tests::{Case, map_channel};
    use crate::services::discord::host_teardown_fixture_test_host::shared_on;
    use crate::services::discord::host_teardown_gate::test_support::{Stored, channel_key};
    let shared = shared_on(pool).await;
    let provider = ProviderKind::Claude;
    let channel_name = "i8128-status-cwd";
    let name = provider.build_tmux_session_name(channel_name);
    map_channel(&shared, channel, channel_name).await;
    shared
        .core
        .lock()
        .await
        .sessions
        .get_mut(&channel)
        .unwrap()
        .current_path = Some("/cached".into());
    Case::Stored(Stored::Hosted)
        .seed(pool, &channel_key(&shared, &name), &name, channel.get())
        .await;
    shared.settings.write().await.owner_user_id = Some(1);
    crate::services::discord::Data {
        shared,
        token: "status-test".into(),
        provider,
    }
}

#[cfg(unix)]
#[tokio::test]
async fn status_prefers_stored_pane_cwd_and_falls_back_on_pane_get_failure_pg() {
    use crate::services::discord::host_defer_gate::tests::{ScriptedTmux, postgres};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::install();
    let (db, pool) = postgres().await;
    let channel = ChannelId::new(1_479_671_302_387_081_002);
    let data = stored_status_data(&pool, channel).await;
    tmux.take_calls();
    for (cwd, expected) in [(Some("/live"), "/live"), (None, "/cached")] {
        let _registry = PaneSnapshot {
            reachable: true,
            cwd,
        }
        .install();
        let status = build_status_report(&data.shared, &data.provider, channel).await;
        assert!(status.contains("- tmux: `alive`"), "{status}");
        assert!(status.contains(&format!("- cwd: `{expected}`")), "{status}");
        assert_eq!(tmux.take_calls(), Vec::<String>::new());
    }
    db.drop().await;
}

#[cfg(unix)]
async fn deferred_status(
    api: &crate::services::discord::admin_host_guard::tests::Recorder,
    data: &crate::services::discord::Data,
    channel: ChannelId,
    via_skill: bool,
) -> String {
    use crate::services::discord::commands::cancel_backstop_tests::invoke_real_slash_action_with_options;
    use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
    use poise::serenity_prelude::UserId;
    use serde_json::{Value, json};

    let (_, gateway_url, gateway) =
        discord_mock::start(discord_mock::DiscordMockState::new()).await;
    let ctx =
        discord_mock::serenity_context(format!("http://127.0.0.1:{}", api.port), gateway_url).await;
    let (command, name, options) = if via_skill {
        (
            super::super::skill::cmd_skill(),
            "skill",
            json!([{"name":"skill","type":3,"value":"status"}]),
        )
    } else {
        (cmd_status(), "status", json!([]))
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
async fn status_defers_before_stored_pane_cwd_failure_pg() {
    use crate::services::discord::admin_host_guard::tests::Recorder;
    use crate::services::discord::host_defer_gate::tests::postgres;
    use crate::services::session_host::herdr_socket_rig_tests::HerdrRig;
    use std::sync::{Arc, OnceLock};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool) = postgres().await;
    let channel = ChannelId::new(1_479_671_302_387_081_003);
    let data = stored_status_data(&pool, channel).await;
    for via_skill in [false, true] {
        let rig = Arc::new(HerdrRig::start());
        rig.show_panes(&["pane-1"]);
        rig.answer("pane.get", serde_json::json!({"type": "pane_info"}));
        let _registry = rig.registry_as_on_this_thread(
            "test-node",
            "herdr.default",
            std::path::Path::new("/adk/herdr.sock"),
            "agentdesk",
        );
        let reads_at_ack = Arc::new(OnceLock::new());
        let observed = reads_at_ack.clone();
        let server = rig.clone();
        let api = Recorder::start_with(Arc::new(move |_, path| {
            if path.ends_with("/callback") {
                observed.set(server.requests().len()).unwrap();
            }
            None
        }))
        .await;
        let status = deferred_status(&api, &data, channel, via_skill).await;
        assert_eq!(reads_at_ack.get(), Some(&0));
        let requests = rig.requests();
        assert!(
            requests
                .iter()
                .filter(|r| r["method"] == "pane.get")
                .count()
                >= 2,
            "{requests:?}"
        );
        assert!(status.contains("- tmux: `alive`"), "{status}");
        assert!(status.contains("- cwd: `/cached`"), "{status}");
    }
    db.drop().await;
}
