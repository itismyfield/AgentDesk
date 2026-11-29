use crate::services::discord::admin_host_guard::tests::Recorder;
use adk_runtime::services::discord::outbound::notification_policy::progress;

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

// Contract: a direct send posts under an outer scope, else its declared purpose, else its source's
// outbox class, judged against the secretary channels of the pinned CLI config.
#[tokio::test(flavor = "current_thread")]
async fn direct_send_push_follows_declared_purpose_then_source_class() {
    use super::manual_delivery::{
        ManualNotification, ResolvedManualMessage, send_authorized_manual_message,
    };
    use adk_runtime::services::discord::outbound::notification_policy::{
        self as policy, NoticeClass,
    };
    use chrono::TimeZone;
    let api = Recorder::start().await;
    let client = super::send_gate::production_manual_outbound_client(api.http.clone());
    let kst = chrono::FixedOffset::east_opt(9 * 3600).unwrap();
    let mut config = crate::config::Config::default();
    config.discord.secretary_channels = vec!["74190302".into()];
    let (answer, progress) = (Some(NoticeClass::Answer), Some(NoticeClass::Progress));
    // (KST hour, channel, source, declared, outer scope, flags)
    for (hour, channel, source, declared, outer, flags) in [
        (23, 74_190_302_u64, "system", None, None, Some(4096)),
        (12, 74_190_302, "system", None, None, None),
        (23, 74_190_302, "headless_turn", None, None, None),
        (23, 74_190_303, "system", None, None, None),
        (23, 74_190_302, "td", answer, None, None),
        (12, 74_190_302, "td", progress, None, Some(4096)),
        (23, 74_190_302, "td", None, None, Some(4096)),
        (
            12,
            74_190_302,
            "retained_input_notice",
            None,
            progress,
            Some(4096),
        ),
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
        let options = super::send_gate::ManualOutboundOptions {
            notice_class: declared,
            ..Default::default()
        };
        let dedup = super::OutboundDeduper::new();
        let send = send_authorized_manual_message(&client, &dedup, request, &options);
        let at = kst.with_ymd_and_hms(2026, 11, 29, hour, 30, 0).unwrap();
        let send = policy::pinned(&config, at.to_utc(), send);
        let (status, _) = match outer {
            Some(class) => policy::scoped(class, send).await,
            None => send.await,
        };
        assert_eq!(status, "200 OK");
        let case = format!("{hour}h {channel} {source} {declared:?} {outer:?}");
        assert_eq!(posted_flags(&api), [flags], "{case}");
    }
}
