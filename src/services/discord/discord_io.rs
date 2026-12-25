use super::*;
use crate::services::discord::outbound::delivery::deliver_outbound;
use crate::services::discord::outbound::{
    DeliveryResult, DiscordOutboundMessage, DiscordOutboundPolicy, HttpOutboundClient,
    shared_outbound_deduper,
};
use poise::serenity_prelude::{CreateAttachment, CreateMessage};
use std::sync::Arc;

/// Check user authorization through `user_is_authorized` and log rejection.
/// Allow-all mode still requires an explicitly configured owner.
pub async fn check_auth(
    user_id: UserId,
    user_name: &str,
    shared: &Arc<SharedData>,
    _token: &str,
) -> bool {
    let uid = user_id.get();
    // One read lock yields both the decision and its diagnostic flag from the
    // same settings; the guard drops before logging.
    let (authorized, owner_missing) = {
        let settings =
            crate::logging::intake_stage::lock_wait("auth_settings_lock", shared.settings.read())
                .await;
        (
            user_is_authorized(&settings, uid),
            settings.owner_user_id.is_none(),
        )
    };

    // This branch selects diagnostics only; the shared predicate decides auth.
    if !authorized {
        let ts = chrono::Local::now().format("%H:%M:%S");
        if owner_missing {
            tracing::info!(
                "  [{ts}] ✗ Rejected: {user_name} (id:{}) — owner_user_id is not configured",
                uid
            );
        } else {
            tracing::info!("  [{ts}] ✗ Rejected: {user_name} (id:{})", uid);
        }
    }

    authorized
}

/// Shared user-authorization predicate for live intake and catch-up.
/// An explicitly configured owner is required, including in allow-all mode.
pub(super) fn user_is_authorized(settings: &DiscordBotSettings, user_id: u64) -> bool {
    settings.owner_user_id.is_some()
        && (settings.allow_all_users
            || settings.owner_user_id == Some(user_id)
            || settings.allowed_user_ids.contains(&user_id))
}

/// Recovered-author authorization through the shared predicate; a separately
/// timed read may observe different settings than live intake did.
pub async fn author_authorized(shared: &Arc<SharedData>, user_id: u64) -> bool {
    let settings = shared.settings.read().await;
    user_is_authorized(&settings, user_id)
}

/// Check if a user is the owner (not just allowed)
pub async fn check_owner(user_id: UserId, shared: &Arc<SharedData>) -> bool {
    let settings = shared.settings.read().await;
    settings.owner_user_id == Some(user_id.get())
}

/// Rate limit helper — ensures minimum 1s gap between API calls per channel
pub async fn rate_limit_wait(shared: &SharedData, channel_id: ChannelId) {
    static GC_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = tokio::time::Instant::now();
    let sleep_until = reserve_api_slot(&shared.api_timestamps, channel_id, now);
    if GC_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 256 == 0 {
        forget_idle_api_slots(&shared.api_timestamps, now);
    }
    tokio::time::sleep_until(sleep_until).await;
}

type ApiSlots = dashmap::DashMap<ChannelId, tokio::time::Instant>;

fn reserve_api_slot(
    slots: &ApiSlots,
    channel_id: ChannelId,
    now: tokio::time::Instant,
) -> tokio::time::Instant {
    let min_gap = tokio::time::Duration::from_secs(1);
    let target = slots
        .get(&channel_id)
        .map_or(now, |last| (*last + min_gap).max(now));
    slots.insert(channel_id, target);
    target
}

fn forget_idle_api_slots(slots: &ApiSlots, now: tokio::time::Instant) {
    let idle_after = tokio::time::Duration::from_secs(600);
    slots.retain(|_, last| now.saturating_duration_since(*last) < idle_after);
}

/// Send a file to a Discord channel (called from CLI --discord-sendfile)
pub async fn send_file_to_channel(
    token: &str,
    channel_id: u64,
    file_path: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let path = std::path::Path::new(file_path);
    if !path.exists() {
        return Err(format!("File not found: {}", file_path).into());
    }

    let http = adk_runtime::services::discord_http::build_serenity_http(token);

    let channel = ChannelId::new(channel_id);
    let attachment = CreateAttachment::path(path).await?;

    super::http::dispatch_channel_message(
        &http,
        channel,
        CreateMessage::new()
            .content(format!(
                "📎 {}",
                path.file_name().unwrap_or_default().to_string_lossy()
            ))
            .add_file(attachment),
    )
    .await?;

    Ok(())
}

/// Send a text message to a Discord channel (called from CLI --discord-sendmessage)
pub async fn send_message_to_channel(
    token: &str,
    channel_id: u64,
    message: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    deliver_channel_message(token, channel_id, message)
        .await
        .map_err(Into::into)
}

async fn deliver_channel_message(
    token: &str,
    channel_id: u64,
    message: &str,
) -> Result<(), String> {
    let mut client = HttpOutboundClient::new(
        adk_runtime::services::discord_http::build_discord_reqwest_client(),
        token.to_string(),
        adk_runtime::services::discord_http::discord_api_base_url(),
    );
    client.agent_channel = Some(ChannelId::new(channel_id));
    let outbound_msg = DiscordOutboundMessage::new(
        format!("discord-io:no-idempotency:{channel_id}"),
        "discord-io:no-idempotency",
        message,
        ChannelId::new(channel_id),
        DiscordOutboundPolicy::review_notification().without_idempotency(),
    );
    match deliver_outbound(&client, shared_outbound_deduper(), outbound_msg).await {
        DeliveryResult::Sent { .. }
        | DeliveryResult::Fallback { .. }
        | DeliveryResult::Duplicate { .. }
        | DeliveryResult::Skip { .. } => Ok(()),
        DeliveryResult::TransientFailure { reason }
        | DeliveryResult::PermanentFailure { reason }
        | DeliveryResult::ConfirmedMissing { reason } => Err(reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const USER_ID: u64 = 100_000_000_000_000_072;
    const OTHER_OWNER_ID: u64 = 343_742_347_365_974_030;

    struct PolicyCase {
        id: &'static str,
        owner_user_id: Option<u64>,
        allow_all_users: bool,
        user_listed: bool,
        expected: bool,
    }

    const fn case(
        id: &'static str,
        owner_user_id: Option<u64>,
        allow_all_users: bool,
        user_listed: bool,
        expected: bool,
    ) -> PolicyCase {
        PolicyCase {
            id,
            owner_user_id,
            allow_all_users,
            user_listed,
            expected,
        }
    }

    /// Every owner / allow-all / allow-list combination with a hand-written
    /// expected answer, never recomputed from the predicate.
    const POLICY_MATRIX: [PolicyCase; 12] = [
        case("C01", None, false, false, false),
        case("C02", None, false, true, false),
        case("C03", None, true, false, false),
        case("C04", None, true, true, false),
        case("C05", Some(USER_ID), false, false, true),
        case("C06", Some(USER_ID), false, true, true),
        case("C07", Some(USER_ID), true, false, true),
        case("C08", Some(USER_ID), true, true, true),
        case("C09", Some(OTHER_OWNER_ID), false, false, false),
        case("C10", Some(OTHER_OWNER_ID), false, true, true),
        case("C11", Some(OTHER_OWNER_ID), true, false, true),
        case("C12", Some(OTHER_OWNER_ID), true, true, true),
    ];

    fn apply_case(settings: &mut DiscordBotSettings, case: &PolicyCase) {
        settings.owner_user_id = case.owner_user_id;
        settings.allow_all_users = case.allow_all_users;
        settings.allowed_user_ids = if case.user_listed {
            vec![USER_ID]
        } else {
            Vec::new()
        };
    }

    fn describe(case: &PolicyCase) -> String {
        format!(
            "{}: owner_configured={} allow_all={} listed={}",
            case.id,
            case.owner_user_id.is_some(),
            case.allow_all_users,
            case.user_listed
        )
    }

    fn oldest_instant() -> tokio::time::Instant {
        let mut oldest = tokio::time::Instant::now();
        let mut step = std::time::Duration::MAX;
        while !step.is_zero() {
            match oldest.checked_sub(step) {
                Some(earlier) => oldest = earlier,
                None => step /= 2,
            }
        }
        oldest
    }

    #[test]
    fn api_slots_are_reserved_and_forgotten_right_after_host_boot() {
        let second = std::time::Duration::from_secs(1);
        let boot = oldest_instant();
        assert!(boot.checked_sub(second).is_none());
        let slots = ApiSlots::new();
        let (busy, idle) = (ChannelId::new(6_082_001), ChannelId::new(6_082_002));
        assert_eq!(reserve_api_slot(&slots, busy, boot), boot);
        assert_eq!(reserve_api_slot(&slots, busy, boot), boot + second);
        assert_eq!(reserve_api_slot(&slots, idle, boot), boot);
        forget_idle_api_slots(&slots, boot);
        assert_eq!(slots.len(), 2);
        forget_idle_api_slots(&slots, boot + second * 600);
        assert!(slots.contains_key(&busy) && !slots.contains_key(&idle));
    }

    #[test]
    fn user_authorization_matches_owner_policy_matrix() {
        let mut mismatches = Vec::new();
        for case in &POLICY_MATRIX {
            let mut settings = DiscordBotSettings::default();
            apply_case(&mut settings, case);
            let requester_id = if case.id == "C05" {
                // Keep the owner-only request independent of the fixture constant.
                100_000_000_000_000_072
            } else {
                USER_ID
            };
            let actual = user_is_authorized(&settings, requester_id);
            if actual != case.expected {
                mismatches.push(format!("{} -> {actual}", describe(case)));
            }
        }
        assert!(mismatches.is_empty(), "policy mismatches: {mismatches:#?}");
    }

    #[test]
    fn standalone_cli_uses_file_preview_policy() {
        use crate::config::snapshot_reader_support::{Fixture, isolated};
        isolated(|| {
            let fixture = Fixture::new();
            let config = "agents:\n  - id: relay\n    name: Relay\n    link_previews: true\n    channels:\n      claude: {id: '7001'}\n";
            fixture.write(config);
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let mock =
                        crate::services::discord::test_fixtures::discord_http::MockDiscord::start()
                            .await;
                    let base = format!("http://127.0.0.1:{}", mock.port);
                    let _env = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
                        "AGENTDESK_DISCORD_API_BASE_URL",
                        std::ffi::OsStr::new(&base),
                    );
                    send_message_to_channel("test-token", 7001, "https://example.test")
                        .await
                        .unwrap();
                    let channel = 7001;

                    let post = mock
                        .requests_for(channel)
                        .into_iter()
                        .find(|request| request.starts_with("POST "))
                        .unwrap();
                    let payload: serde_json::Value =
                        serde_json::from_str(post.splitn(3, ' ').nth(2).unwrap()).unwrap();
                    assert_eq!(payload["flags"], 0, "{post}");
                });
        });
    }

    #[tokio::test(flavor = "current_thread")]
    async fn live_and_catch_up_authorization_match_expected_policy_matrix() {
        let shared = crate::services::discord::make_shared_data_for_tests();
        let mut mismatches = Vec::new();
        for case in &POLICY_MATRIX {
            {
                let mut settings = shared.settings.write().await;
                apply_case(&mut settings, case);
            }
            let live = check_auth(UserId::new(USER_ID), "matrix-user", &shared, "").await;
            let catch_up = author_authorized(&shared, USER_ID).await;
            if live != case.expected {
                mismatches.push(format!("check_auth {} -> {live}", describe(case)));
            }
            if catch_up != case.expected {
                mismatches.push(format!(
                    "author_authorized {} -> {catch_up}",
                    describe(case)
                ));
            }
            if live != catch_up {
                mismatches.push(format!("live/catch-up split {}", describe(case)));
            }
        }
        assert!(mismatches.is_empty(), "wrapper mismatches: {mismatches:#?}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cli_send_message_wire_allowed_mentions_preserves_users_and_default_client() {
        use axum::{Json, Router, extract::State, routing::post};
        use serde_json::{Value, json};
        use std::sync::Mutex;

        use crate::services::discord::outbound::DiscordOutboundClient;

        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let payloads = Arc::new(Mutex::new(Vec::<Value>::new()));
        let app =
            Router::new()
                .route(
                    "/api/v10/channels/7001/messages",
                    post(
                        |State(payloads): State<Arc<Mutex<Vec<Value>>>>,
                         Json(payload): Json<Value>| async move {
                            payloads.lock().expect("payload lock").push(payload);
                            Json(json!({"id": "9001"}))
                        },
                    ),
                )
                .with_state(Arc::clone(&payloads));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind Discord proxy");
        let base = format!("http://{}", listener.local_addr().expect("proxy address"));
        let _env = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_DISCORD_API_BASE_URL",
            std::ffi::OsStr::new(&base),
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve Discord proxy");
        });

        let content = "<@42> @everyone @here <@&99>";
        send_message_to_channel("test-token", 7001, content)
            .await
            .expect("send public CLI message");
        let default_content = "<@42> @everyone @here <@&99> default client";
        HttpOutboundClient::new(
            reqwest::Client::new(),
            "test-token",
            format!("{base}/api/v10"),
        )
        .post_message("7001", default_content)
        .await
        .expect("send default HTTP client message");
        server.abort();

        let payloads = payloads.lock().expect("payload lock");
        assert_eq!(payloads.len(), 2);
        assert_eq!(payloads[0]["content"], content);
        assert_eq!(payloads[0]["allowed_mentions"]["parse"], json!(["users"]));
        assert_eq!(payloads[1]["content"], default_content);
        assert_eq!(payloads[1]["allowed_mentions"]["parse"], json!(["users"]));
    }
}
