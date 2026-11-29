use adk_runtime::services::discord::outbound::notification_policy::progress;
use crate::services::discord::admin_host_guard::tests::Recorder;

fn posted_flags(api: &Recorder) -> Vec<Option<u64>> {
    api.take()
        .iter()
        .filter_map(|call| {
            call.strip_prefix("POST ")?
                .split_once(' ')
                .map(|(_, body)| body.to_owned())
        })
        .map(|body| serde_json::from_str::<serde_json::Value>(&body).unwrap()["flags"].as_u64())
        .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn scoped_progress_silences_the_shared_card_and_relay_builders() {
    use crate::services::discord::{gateway, http};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let mut config = crate::config::Config::default();
    config.discord.secretary_channels = vec!["74190301".into()];
    crate::config_live_reload::install(config);
    let (api, shared) = (
        Recorder::start().await,
        crate::services::discord::make_shared_data_for_tests(),
    );
    let channel = poise::serenity_prelude::ChannelId::new(74_190_301);
    let card = gateway::send_outbound_message_with_nonce_classified(
        api.http.clone(),
        shared,
        channel,
        "card",
        "card-nonce-0001",
    );
    let _ = progress(card).await;
    let _ = progress(http::send_channel_message(&api.http, channel, "panel")).await;
    let _ = http::send_channel_message(&api.http, channel, "answer").await;
    assert_eq!(posted_flags(&api), [Some(4096), Some(4096), None]);
}

// Contract: a direct send (`agentdesk send`, `/api/discord/send`) takes its source's outbox
// class, so a system notice reaches a secretary channel silently only in KST quiet hours.
#[tokio::test(flavor = "current_thread")]
async fn direct_send_push_follows_source_class_and_quiet_hours() {
    use super::manual_delivery::{
        ManualNotification, ResolvedManualMessage, send_authorized_manual_message,
    };
    use chrono::TimeZone;
    let api = Recorder::start().await;
    let client = super::send_gate::production_manual_outbound_client(api.http.clone());
    let kst = chrono::FixedOffset::east_opt(9 * 3600).unwrap();
    let options = super::send_gate::ManualOutboundOptions::default();
    for (hour, channel, source, flags) in [
        (23, 74_190_302_u64, "system", Some(4096)),
        (12, 74_190_302, "system", None),
        (23, 74_190_302, "headless_turn", None),
        (23, 74_190_303, "system", None),
    ] {
        let (id, target) = (channel.to_string(), format!("channel:{channel}"));
        let notification = ManualNotification {
            channel_id: &id,
            content: "notice",
            bot: "notify",
            source,
            summary: None,
            delivery_id: None,
            headless_nonce_enabled: false,
            attachment: None,
        };
        let request = ResolvedManualMessage {
            channel_id_raw: channel,
            target: &target,
            notification,
            pg_pool: None,
            record_transcript: false,
            transcript_source_label: None,
        };
        let dedup = super::OutboundDeduper::new();
        let send = send_authorized_manual_message(&client, &dedup, request, &options);
        let at = kst.with_ymd_and_hms(2026, 11, 29, hour, 30, 0).unwrap();
        let channels = vec!["74190302".to_string()];
        let (status, _) = super::notification_policy::pinned(channels, at.to_utc(), send).await;
        assert_eq!(status, "200 OK");
        assert_eq!(posted_flags(&api), [flags], "{hour}h {channel} {source}");
    }
}
