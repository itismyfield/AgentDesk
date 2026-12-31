use super::*;
use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support::record};
use crate::domain::ids::ChannelId;
use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};

const TMUX: &str = "AgentDesk-claude-s1b-owner";

#[tokio::test(flavor = "current_thread")]
async fn a_threads_settings_owner_follows_its_own_execution_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = crate::services::chat::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let (parent, thread) = (8_118_470, 8_118_471);
    let _hosts = crate::config::session_hosts::force_for_test(Some("other"), &[(parent, "other")]);
    let _thread = force_relation_for_test(thread, Relation::Child { parent });
    let key = crate::services::chat::adk_session::build_namespaced_session_key(
        &shared.token_hash,
        &ProviderKind::Claude,
        TMUX,
    );
    let seed = |raw: Option<serde_json::Value>| {
        let (pool, key, token) = (pool.clone(), key.clone(), shared.token_hash.clone());
        async move {
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, identity_kind,
                                       discord_token_hash, channel_id, hosted_execution)
                 VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3, $4)
                 ON CONFLICT (session_key) DO UPDATE SET hosted_execution = EXCLUDED.hosted_execution",
            )
            .bind(&key)
            .bind(&token)
            .bind(thread.to_string())
            .bind(raw)
            .execute(&pool)
            .await
            .unwrap();
        }
    };
    let check = || shared.check_settings_owner(&ProviderKind::Claude, ChannelId::new(thread));
    seed(None).await;
    assert!(
        check()
            .await
            .unwrap_err()
            .to_string()
            .contains("컴퓨터 `other`가 맡은 채널")
    );
    let mut owner =
        crate::db::dispatched_sessions::hosted_execution::test_support::owner(&thread.to_string());
    owner.discord_token_hash = shared.token_hash.clone();
    owner.owner_node = "other".into();
    owner.logical_key = TMUX.into();
    owner.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
    let mut pending = record(&owner, "nonce-owner", HostedState::Pending);
    let launch = pending.launch.as_mut().unwrap();
    launch.endpoint_config_key = "other-endpoint".into();
    launch.socket_addr = "/adk/hosted/agentdesk.sock".into();
    seed(Some(serde_json::to_value(&pending).unwrap())).await;
    let remote = check().await.unwrap_err().to_string();
    assert!(remote.contains("컴퓨터 `other`가 맡은 채널"), "{remote}");

    let mut bound = record(&owner, "nonce-owner", HostedState::Bound);
    let at = bound.location.as_mut().unwrap();
    (at.execution_node, at.endpoint_config_key) = ("other".into(), "other-endpoint".into());
    (at.socket_addr, at.named_session) = ("/adk/hosted/agentdesk.sock".into(), "agentdesk".into());
    seed(Some(serde_json::to_value(&bound).unwrap())).await;
    let unavailable = check().await.unwrap_err().to_string();
    assert!(
        unavailable.starts_with("세션의 실행 컴퓨터를 확인하지 못했어요. 설정을 바꾸지 않았어요. "),
        "{unavailable}"
    );

    #[cfg(unix)]
    {
        use crate::services::chat::{
            Data,
            actions::{channel_settings::SettingOutcome, tuimode},
            terminal::relay_e2e::discord_mock,
        };
        use crate::services::cluster::intake_router_hook::{
            IntakeRouterDecision, IntakeRoutingMode, pg_tests::ctx_for_channel, try_route_intake,
        };
        use crate::services::session_host::terminal_choice::{saved_mode, switch_mode};
        let mock = discord_mock::DiscordMockState::new();
        mock.add_thread(thread, parent);
        let (proxy, gateway, server) = discord_mock::start(mock).await;
        let ctx = discord_mock::serenity_context(proxy, gateway).await;
        let user: poise::serenity_prelude::User =
            serde_json::from_value(discord_mock::discord_user_json(101, "person", false)).unwrap();
        let data = Data {
            shared: shared.clone(),
            token: "test-token".into(),
            provider: ProviderKind::Claude,
        };
        seed(None).await;
        sqlx::query(
            "UPDATE sessions SET instance_id='other', last_heartbeat=NOW() WHERE session_key=$1",
        )
        .bind(&key)
        .execute(&pool)
        .await
        .unwrap();
        let capabilities = serde_json::json!({"intake_worker": {"enabled":true,"providers":["claude"],
            "features":["preserve_on_cancel_v1"]}});
        sqlx::query("INSERT INTO worker_nodes (instance_id,status,role,effective_role,capabilities,last_heartbeat_at)
            VALUES ('other','online','worker','worker',$1,NOW())")
            .bind(capabilities).execute(&pool).await.unwrap();
        let scope = parent.to_string();
        let destination = thread.to_string();
        sqlx::query("INSERT INTO agents (id,name,provider,discord_channel_id) VALUES ('thread-owner','Fixture','claude',$1)")
            .bind(&scope).execute(&pool).await.unwrap();
        let before = saved_mode(thread);
        let replies = std::sync::Mutex::new(Vec::new());
        let outcome = tuimode::answer(
            &data,
            (
                &crate::services::chat::outbound::channel::turn_io(&ctx.http),
                ChannelId::new(thread),
                (crate::services::chat::ids::user_id(user.id), &user.name),
            ),
            (99, false),
            Some(tuimode::TuiMode::Off),
            async { Ok(()) },
            |reply| {
                replies.lock().unwrap().push(reply);
                std::future::ready(Ok(()))
            },
        )
        .await
        .unwrap();
        assert!(matches!(outcome, Some(SettingOutcome::Refused)));
        let replies = replies.into_inner().unwrap();
        assert!(
            matches!(replies.as_slice(), [reply] if reply.contains("컴퓨터 `other`가 맡은 채널")),
            "{replies:?}"
        );
        assert_eq!(saved_mode(thread), before);
        assert_eq!(switch_mode(thread), None);
        let mut input = ctx_for_channel(IntakeRoutingMode::Enforce, &destination);
        input.policy_channel_id = &scope;
        input.verified_human = true;
        let sent = try_route_intake(&pool, &input).await;
        assert!(
            matches!(&sent, IntakeRouterDecision::Forwarded { target_instance_id, .. } if target_instance_id == "other"),
            "{sent:?}"
        );
        let repeated = try_route_intake(&pool, &input).await;
        assert!(
            matches!(repeated, IntakeRouterDecision::SkippedDuplicate { .. }),
            "{repeated:?}"
        );
        let claim = || {
            crate::db::intake_outbox::claim_pending_for_target(&pool, "other", "claude", "fixture")
        };
        let item = claim().await.unwrap().unwrap();
        assert_eq!(
            (item.channel_id.as_str(), item.user_text.as_str()),
            (destination.as_str(), input.user_text)
        );
        assert!(claim().await.unwrap().is_none());
        server.abort();
    }

    pool.close().await;
    db.drop().await;
}
