use super::*;
use crate::domain::outbound::result::FallbackUsed;
use crate::services::discord::outbound::delivery::{deliver_outbound, first_raw_message_id};
use crate::services::discord::outbound::message::OutboundTarget;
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

/// Check for pending DM replies and consume them. The answer text is stored
/// in the consumed row's context (as `_answer`), and a notification is sent
/// to the source agent's Discord channel so its session can process the reply.
pub async fn try_handle_pending_dm_reply(
    pg_pool: Option<&sqlx::PgPool>,
    msg: &serenity::Message,
) -> bool {
    if msg.author.bot || msg.guild_id.is_some() {
        return false;
    }
    let answer = msg.content.trim();
    if answer.is_empty() {
        return false;
    }
    let user_id_str = msg.author.id.get().to_string();
    let username = msg.author.name.clone();
    let answer_owned = answer.to_string();
    match consume_pending_dm_reply(pg_pool, &user_id_str, &answer_owned).await {
        Some(info) => {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ✉️ DM reply consumed: user={} agent={} id={}",
                msg.author.id.get(),
                info.source_agent,
                info.id
            );

            // Notify the source agent's Discord channel (inline, not fire-and-forget)
            if let Err(e) = notify_source_agent(
                pg_pool,
                &info.source_agent,
                info.id,
                info.channel_id.as_deref(),
                &username,
                &info.answer,
                &info.context,
            )
            .await
            {
                tracing::warn!("  [dm-reply] notify source agent failed: {e}");
                // Record failure in context so readConsumed can detect it
                let reply_id = info.id;
                let err_msg = format!("{e}");
                let _ = crate::services::discord_dm_reply_store::mark_pending_dm_reply_notify_failed_db(
                    pg_pool,
                    reply_id,
                    &err_msg,
                )
                .await;
            }

            true
        }
        None => false,
    }
}

/// Send a notification to the source agent's Discord channel about the DM reply.
/// Prefers the stored `channel_id` from the pending row (alt/thread channels);
/// falls back to `agents.discord_channel_id` only if none was stored.
async fn notify_source_agent(
    pg_pool: Option<&sqlx::PgPool>,
    source_agent: &str,
    reply_id: i64,
    stored_channel_id: Option<&str>,
    username: &str,
    answer: &str,
    context: &serde_json::Value,
) -> Result<(), String> {
    let token = crate::credential::read_bot_token(
        crate::domain::bot_role::UtilityBotRole::Announce.alias(),
    )
    .ok_or("no announce bot token configured")?;

    // Prefer the stored channel_id from the pending row (supports alt/thread channels)
    let channel_id: u64 = if let Some(ch) = stored_channel_id {
        resolve_channel_to_u64(ch)?
    } else {
        let pg_pool = pg_pool.ok_or("postgres pool unavailable during agent lookup")?;
        let raw = crate::services::agent_channels::resolve_agent_primary_channel_pg(
            pg_pool,
            source_agent,
        )
        .await
        .map_err(|e| format!("agent lookup failed for {source_agent}: {e}"))?
        .ok_or("agent has no primary channel")?;
        resolve_channel_to_u64(&raw)?
    };

    let message = format_dm_reply_notification(reply_id, username, answer, context)?;
    let minimal_fallback = format!(
        "DM_REPLY:{reply_id} from {username}: [reply notification omitted because Discord rejected the full payload]"
    );
    let delivery = deliver_channel_message(
        &token,
        channel_id,
        &message,
        Some(DiscordIoDeliveryId {
            correlation_id: format!("dm_reply:{reply_id}"),
            semantic_event_id: format!("dm_reply:{reply_id}:source_notification"),
        }),
        Some(&minimal_fallback),
    )
    .await?;
    tracing::info!(
        delivery_status = delivery.status,
        fallback_kind = ?delivery.fallback_kind,
        message_id = ?delivery.message_id,
        reply_id,
        source_agent,
        "[dm-reply] source notification delivery recorded"
    );
    Ok(())
}

fn format_dm_reply_notification(
    reply_id: i64,
    username: &str,
    answer: &str,
    context: &serde_json::Value,
) -> Result<String, String> {
    let context_json = serde_json::to_string(&notification_context(context))
        .map_err(|e| format!("serialize dm reply context: {e}"))?;
    Ok(format!(
        "DM_REPLY:{reply_id} from {username}: {answer}\ncontext={context_json}"
    ))
}

fn notification_context(context: &serde_json::Value) -> serde_json::Value {
    match context {
        serde_json::Value::Object(map) => {
            let mut cleaned = map.clone();
            cleaned.remove("_answer");
            cleaned.remove("_notify_failed");
            cleaned.remove("_notify_error");
            serde_json::Value::Object(cleaned)
        }
        _ => context.clone(),
    }
}

/// Parse a channel identifier — numeric ID or name alias (e.g. "윤호네비서") → u64.
fn resolve_channel_to_u64(raw: &str) -> Result<u64, String> {
    raw.parse::<u64>().or_else(|_| {
        crate::config::resolve_channel_alias(raw)
            .ok_or_else(|| format!("cannot resolve channel '{raw}'"))
    })
}

/// Retry DM reply notifications that previously failed (`_notify_failed` in context).
/// Called from the 5-min tick loop.
pub async fn retry_failed_dm_notifications(pg_pool: Option<&sqlx::PgPool>) {
    let entries =
        match crate::services::discord_dm_reply_store::load_failed_consumed_dm_replies_db(pg_pool)
            .await
        {
            Ok(entries) => entries,
            Err(error) => {
                tracing::warn!("  [dm-reply] list failed notifications: {error}");
                return;
            }
        };

    if entries.is_empty() {
        return;
    }

    for entry in entries {
        let ctx: serde_json::Value =
            serde_json::from_str(&entry.context_json).unwrap_or(serde_json::json!({}));
        let answer = ctx.get("_answer").and_then(|v| v.as_str()).unwrap_or("");
        if answer.is_empty() {
            continue;
        }

        match notify_source_agent(
            pg_pool,
            &entry.source_agent,
            entry.id,
            entry.channel_id.as_deref(),
            "(retry)",
            answer,
            &ctx,
        )
        .await
        {
            Ok(()) => {
                // Clear _notify_failed on success
                let _ = crate::services::discord_dm_reply_store::clear_pending_dm_reply_notify_failure_db(
                    pg_pool,
                    entry.id,
                )
                .await;
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] ✉️ DM reply retry OK: id={} agent={}",
                    entry.id,
                    entry.source_agent
                );
            }
            Err(e) => {
                tracing::warn!("  [dm-reply] retry still failing id={}: {e}", entry.id);
            }
        }
    }
}

struct ConsumedDmReply {
    id: i64,
    source_agent: String,
    answer: String,
    context: serde_json::Value,
    channel_id: Option<String>,
}

async fn consume_pending_dm_reply(
    pg_pool: Option<&sqlx::PgPool>,
    user_id: &str,
    answer: &str,
) -> Option<ConsumedDmReply> {
    let row =
        crate::services::discord_dm_reply_store::load_oldest_pending_dm_reply_db(pg_pool, user_id)
            .await
            .ok()??;

    // Merge the answer into the context JSON
    let mut context: serde_json::Value =
        serde_json::from_str(&row.context_json).unwrap_or(serde_json::json!({}));
    let notification_context = context.clone();
    context["_answer"] = serde_json::Value::String(answer.to_string());
    let updated_context = serde_json::to_string(&context).unwrap_or_default();

    // CAS: only mark consumed if still pending (guards against race)
    let updated = crate::services::discord_dm_reply_store::mark_pending_dm_reply_consumed_db(
        pg_pool,
        row.id,
        &updated_context,
    )
    .await
    .ok()?;
    if !updated {
        return None;
    }

    Some(ConsumedDmReply {
        id: row.id,
        source_agent: row.source_agent,
        answer: answer.to_string(),
        context: notification_context,
        channel_id: row.channel_id,
    })
}

/// Rate limit helper — ensures minimum 1s gap between API calls per channel
pub async fn rate_limit_wait(shared: &SharedData, channel_id: ChannelId) {
    let min_gap = tokio::time::Duration::from_millis(1000);
    let sleep_until = {
        let now = tokio::time::Instant::now();
        let default_ts = now - tokio::time::Duration::from_secs(10);
        let last_ts = shared
            .api_timestamps
            .get(&channel_id)
            .map(|r| *r.value())
            .unwrap_or(default_ts);
        let earliest_next = last_ts + min_gap;
        let target = if earliest_next > now {
            earliest_next
        } else {
            now
        };
        shared.api_timestamps.insert(channel_id, target);

        // #2044 F5: lazy GC of stale `api_timestamps` entries. The map
        // accumulates one entry per ChannelId ever rate-limited (every
        // dispatch thread creates a fresh ChannelId) and was never
        // pruned outside the dedicated session-expire path
        // (`mod.rs::cleanup_expired_sessions`). On long-lived dcserver
        // instances that meant unbounded growth + DashMap shard
        // contention even after threads closed.
        //
        // Amortize sweep cost by running every ~256 calls; remove any
        // entry whose target is more than 10 minutes in the past
        // (effectively idle channels we will not rate-limit again any
        // time soon — when they do reappear `insert` re-creates them).
        {
            static GC_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let count = GC_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if count % 256 == 0 {
                let gc_cutoff = now - tokio::time::Duration::from_secs(600);
                shared
                    .api_timestamps
                    .retain(|_, last_target| *last_target > gc_cutoff);
            }
        }

        target
    };
    tokio::time::sleep_until(sleep_until).await;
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

    let http = serenity::Http::new(token);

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
    deliver_channel_message(token, channel_id, message, None, None)
        .await
        .map(|_| ())
        .map_err(Into::into)
}

/// Send a text message to a Discord user DM (called from CLI --discord-senddm)
pub async fn send_message_to_user(
    token: &str,
    user_id: u64,
    message: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let http = serenity::Http::new(token);
    let dm_channel = UserId::new(user_id).create_dm_channel(&http).await?;

    deliver_channel_message(token, dm_channel.id.get(), message, None, None)
        .await
        .map(|_| ())
        .map_err(Into::into)
}

#[derive(Clone, Debug)]
struct DiscordIoDeliveryId {
    correlation_id: String,
    semantic_event_id: String,
}

#[derive(Clone, Debug)]
struct DiscordIoDeliveryReport {
    status: &'static str,
    message_id: Option<String>,
    fallback_kind: Option<&'static str>,
}

async fn deliver_channel_message(
    token: &str,
    channel_id: u64,
    message: &str,
    delivery_id: Option<DiscordIoDeliveryId>,
    minimal_fallback: Option<&str>,
) -> Result<DiscordIoDeliveryReport, String> {
    let client = HttpOutboundClient::new(
        reqwest::Client::new(),
        token.to_string(),
        adk_runtime::services::discord_http::discord_api_base_url(),
    );
    let mut policy = DiscordOutboundPolicy::review_notification();
    if delivery_id.is_none() {
        policy = policy.without_idempotency();
    }
    let (correlation_id, semantic_event_id) = delivery_id
        .as_ref()
        .map(|delivery_id| {
            (
                delivery_id.correlation_id.clone(),
                delivery_id.semantic_event_id.clone(),
            )
        })
        .unwrap_or_else(|| {
            (
                format!("discord-io:no-idempotency:{channel_id}"),
                "discord-io:no-idempotency".to_string(),
            )
        });
    let mut outbound_msg = DiscordOutboundMessage::new(
        correlation_id,
        semantic_event_id,
        message,
        OutboundTarget::Channel(poise::serenity_prelude::ChannelId::new(channel_id)),
        policy,
    );
    if let Some(summary) = minimal_fallback
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        outbound_msg = outbound_msg.with_summary(summary.to_string());
    }

    match deliver_outbound(&client, shared_outbound_deduper(), outbound_msg, None).await {
        DeliveryResult::Sent { messages, .. } => Ok(DiscordIoDeliveryReport {
            status: "success",
            message_id: first_raw_message_id(&messages),
            fallback_kind: None,
        }),
        DeliveryResult::Fallback {
            messages,
            fallback_used,
            ..
        } => Ok(DiscordIoDeliveryReport {
            status: "fallback",
            message_id: first_raw_message_id(&messages),
            fallback_kind: Some(match fallback_used {
                FallbackUsed::MinimalFallback => "minimal_fallback",
                FallbackUsed::LengthSplit => "chunked",
                FallbackUsed::FileAttachment => "file_attachment",
                FallbackUsed::ParentChannel => "parent_channel",
                FallbackUsed::LengthCompacted => "truncated",
            }),
        }),
        DeliveryResult::Duplicate {
            existing_messages, ..
        } => Ok(DiscordIoDeliveryReport {
            status: "duplicate",
            message_id: first_raw_message_id(&existing_messages),
            fallback_kind: None,
        }),
        DeliveryResult::Skip { .. } => Ok(DiscordIoDeliveryReport {
            status: "skip",
            message_id: None,
            fallback_kind: None,
        }),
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
                    "/channels/7001/messages",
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
        HttpOutboundClient::new(reqwest::Client::new(), "test-token", base)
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
