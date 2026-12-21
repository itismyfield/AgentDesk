use super::*;
use crate::services::discord::admin_host_guard::tests::Recorder;
use poise::serenity_prelude::ChannelId;

#[tokio::test]
async fn herdr_saved_fast_and_goals_resets_are_consumed_with_one_notice() {
    use super::super::config::update_channel_fast_mode;

    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let discord = Recorder::start().await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let token = "test-token";
    shared.http.cached_bot_token.set(token.to_owned()).unwrap();
    let channel = ChannelId::new(868801);
    let provider = ProviderKind::Codex;
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let _hosts =
        crate::config::session_hosts::force_for_test(Some(&local), &[(channel.get(), &local)]);
    update_channel_fast_mode(&shared, token, channel, &provider, true, channel)
        .await
        .unwrap();
    {
        let mut settings = shared.settings.write().await;
        settings
            .channel_codex_goals
            .insert(channel.to_string(), true);
        settings
            .channel_codex_goals_reset_pending
            .insert(channel.to_string());
        settings.try_save_bot_settings(token).unwrap();
    }
    shared
        .overrides
        .codex_goals_session_reset_pending
        .insert(channel);
    sync_session_reset_pending(&shared, channel);
    // The older model writer could leave this marker on the same session.
    shared.overrides.model_session_reset_pending.insert(channel);

    for _ in 0..3 {
        reset_provider_session_if_pending(
            &discord.http,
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
    assert!(!shared.overrides.session_reset_pending.contains(&channel));
    let saved = crate::services::discord::settings::load_bot_settings(token);
    assert!(saved.channel_fast_mode_reset_pending.is_empty());
    assert!(saved.channel_codex_goals_reset_pending.is_empty());
    assert!(saved.channel_fast_modes[&channel.to_string()]);
    assert!(saved.channel_codex_goals[&channel.to_string()]);
}
