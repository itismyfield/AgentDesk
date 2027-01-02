#[cfg(unix)]
use super::*;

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
