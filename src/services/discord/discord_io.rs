use super::*;
use crate::services::chat::outbound::delivery::{deliver_outbound, delivery_raw_message_id};
use crate::services::chat::outbound::{
    DiscordOutboundMessage, DiscordOutboundPolicy, HttpOutboundClient, shared_outbound_deduper,
};
use poise::serenity_prelude::{CreateAttachment, CreateMessage};

pub async fn rate_limit_wait(slots: &ApiSlots, channel_id: ChannelId) {
    static GC_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = tokio::time::Instant::now();
    let sleep_until = reserve_api_slot(slots, channel_id, now);
    if GC_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 256 == 0 {
        forget_idle_api_slots(slots, now);
    }
    tokio::time::sleep_until(sleep_until).await;
}

pub use crate::services::chat::outbound::bot_http::ApiSlots;

fn reserve_api_slot(
    slots: &ApiSlots,
    channel_id: ChannelId,
    now: tokio::time::Instant,
) -> tokio::time::Instant {
    let min_gap = tokio::time::Duration::from_secs(1);
    *slots
        .entry(channel_id)
        .and_modify(|last| *last = (*last + min_gap).max(now))
        .or_insert(now)
}

fn forget_idle_api_slots(slots: &ApiSlots, now: tokio::time::Instant) {
    let idle_after = tokio::time::Duration::from_secs(600);
    slots.retain(|_, last| now.saturating_duration_since(*last) < idle_after);
}

pub async fn send_file_to_channel(
    token: &str,
    channel_id: u64,
    file_path: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let path = std::path::Path::new(file_path);
    if !path.exists() {
        return Err(format!("File not found: {}", file_path).into());
    }

    let http = crate::services::chat::outbound::rest::build_serenity_http(token);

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

pub async fn send_message_to_channel(
    token: &str,
    channel_id: u64,
    message: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut client = HttpOutboundClient::new(
        adk_runtime::services::discord_http::build_discord_reqwest_client(),
        token.to_string(),
        adk_runtime::services::discord_http::discord_api_base_url(),
    );
    client.agent_channel = Some(ChannelId::new(channel_id));
    for part in crate::domain::message_split::inline_parts(message) {
        let outbound_msg = DiscordOutboundMessage::new(
            format!("discord-io:no-idempotency:{channel_id}"),
            "discord-io:no-idempotency",
            part,
            ChannelId::new(channel_id),
            DiscordOutboundPolicy::preserve_inline_content().without_idempotency(),
        );
        let result = deliver_outbound(&client, shared_outbound_deduper(), outbound_msg).await;
        delivery_raw_message_id(result)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "discord_io/tests"]
mod tests {
    use super::*;
    use std::sync::Arc;

    use crate::services::chat::settings::{author_authorized, check_auth};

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
    fn concurrent_posts_to_one_channel_reserve_distinct_seconds() {
        let slots = ApiSlots::new();
        let now = tokio::time::Instant::now();
        let start = std::sync::Barrier::new(12);
        let mut times = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..12)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        reserve_api_slot(&slots, ChannelId::new(708), now)
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect::<Vec<_>>()
        });
        times.sort_unstable();
        assert!(
            times
                .windows(2)
                .all(|pair| pair[1] - pair[0] >= std::time::Duration::from_secs(1))
        );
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
                        crate::services::chat::test_fixtures::discord_http::MockDiscord::start()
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
        let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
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

        use crate::services::chat::outbound::DiscordOutboundClient;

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
