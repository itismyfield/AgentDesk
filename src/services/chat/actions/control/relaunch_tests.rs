use super::*;
use crate::domain::ids::ChannelId;
use crate::services::chat::admin_host_guard::tests::Recorder;

#[tokio::test]
async fn hosted_saved_fast_and_model_resets_are_consumed_with_one_notice() {
    use super::super::provider_settings::{
        update_channel_fast_mode, update_channel_model_override,
    };

    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "CODEX_HOME",
        root.path(),
    );
    let discord = Recorder::start().await;
    let _rest = crate::services::chat::state::test_rest::install(discord.http.clone());
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    let token = "test-token";
    shared.http.cached_bot_token.set(token.to_owned()).unwrap();
    let channel = ChannelId::new(868801);
    let provider = ProviderKind::Codex;
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let _unhosted = crate::config::session_hosts::force_for_test(None, &[]);
    update_channel_fast_mode(&shared, token, channel, &provider, true, channel)
        .await
        .unwrap();
    update_channel_model_override(&shared, token, channel, &provider, Some("gpt-5.5".into()))
        .await
        .unwrap();
    let _hosts =
        crate::config::session_hosts::force_for_test(Some(&local), &[(channel.get(), &local)])
            .with_screen();

    shared
        .settings
        .write()
        .await
        .channel_relaunch_pending
        .insert(channel.to_string());
    for _ in 0..3 {
        reset_provider_session_if_pending(
            crate::services::chat::outbound::channel::turn_io(&discord.http),
            &shared,
            &provider,
            channel,
            channel,
            None,
        )
        .await;
    }

    let notices = discord.take();
    assert_eq!(notices.len(), 1, "{notices:?}");
    let notice = &notices[0];
    assert!(notice.contains("다음 세션"), "{notice}");
    assert!(!notice.contains("reset pending"), "{notice}");
    let saved = crate::services::chat::settings::load_bot_settings(token);
    assert!(saved.channel_fast_mode_reset_pending.is_empty());
    assert!(saved.channel_fast_modes[&channel.to_string()]);
    assert!(
        saved
            .channel_relaunch_pending
            .contains(&channel.to_string())
    );
    for provider in [
        ProviderKind::Antigravity,
        ProviderKind::Unsupported("fixture".into()),
    ] {
        assert!(
            reset_provider_session_if_pending(
                crate::services::chat::outbound::channel::turn_io(&discord.http),
                &shared,
                &provider,
                channel,
                channel,
                None,
            )
            .await
            .is_none()
        );
        assert!(
            shared
                .settings
                .read()
                .await
                .channel_relaunch_pending
                .contains(&channel.to_string())
        );
    }
    assert!(discord.take().is_empty());
    for _ in 0..3 {
        reset_provider_session_if_pending(
            crate::services::chat::outbound::channel::turn_io(&discord.http),
            &shared,
            &ProviderKind::Claude,
            channel,
            channel,
            None,
        )
        .await;
    }
    assert_eq!(discord.take().len(), 1);
    assert!(
        crate::services::chat::settings::load_bot_settings(token)
            .channel_relaunch_pending
            .is_empty()
    );
}
