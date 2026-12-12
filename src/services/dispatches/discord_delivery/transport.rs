use sqlx::PgPool;

use super::HttpDispatchTransport;

use crate::domain::outbound::port::{DispatchMessagePostError, DispatchMessagePostErrorKind};

pub use adk_runtime::services::discord_http::raw_message::{
    DISCORD_RATE_LIMIT_MAX_BACKOFF, discord_error_code_from_body, edit_raw_message_once,
    is_discord_length_error, parse_retry_after, post_raw_message_once,
};
pub use adk_runtime::services::discord_http::{discord_api_base_url, discord_api_url};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewFollowupKind {
    Pass,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct DispatchNotifyDeliveryResult {
    pub status: String,
    pub dispatch_id: String,
    pub action: String,
    pub correlation_id: Option<String>,
    pub semantic_event_id: Option<String>,
    pub target_channel_id: Option<String>,
    pub message_id: Option<String>,
    pub fallback_kind: Option<String>,
    pub detail: Option<String>,
}

impl DispatchNotifyDeliveryResult {
    pub fn success(
        dispatch_id: impl Into<String>,
        action: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            status: "success".to_string(),
            dispatch_id: dispatch_id.into(),
            action: action.into(),
            correlation_id: None,
            semantic_event_id: None,
            target_channel_id: None,
            message_id: None,
            fallback_kind: None,
            detail: Some(detail.into()),
        }
    }

    pub fn duplicate(dispatch_id: impl Into<String>, detail: impl Into<String>) -> Self {
        let dispatch_id = dispatch_id.into();
        Self {
            status: "duplicate".to_string(),
            action: "notify".to_string(),
            correlation_id: Some(format!("dispatch:{dispatch_id}")),
            semantic_event_id: Some(format!("dispatch:{dispatch_id}:notify")),
            dispatch_id,
            target_channel_id: None,
            message_id: None,
            fallback_kind: None,
            detail: Some(detail.into()),
        }
    }

    pub fn permanent_failure(
        dispatch_id: impl Into<String>,
        action: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            status: "permanent_failure".to_string(),
            dispatch_id: dispatch_id.into(),
            action: action.into(),
            correlation_id: None,
            semantic_event_id: None,
            target_channel_id: None,
            message_id: None,
            fallback_kind: None,
            detail: Some(detail.into()),
        }
    }

    pub fn with_thread_creation_fallback(mut self, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        self.status = "fallback".to_string();
        self.fallback_kind = Some(match self.fallback_kind.take() {
            Some(existing) => format!("ThreadCreationParentChannel+{existing}"),
            None => "ThreadCreationParentChannel".to_string(),
        });
        self.detail = Some(match self.detail.take() {
            Some(existing) if !existing.trim().is_empty() => format!("{detail}; {existing}"),
            _ => detail,
        });
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct DispatchMessagePostOutcome {
    pub message_id: String,
    pub delivery: DispatchNotifyDeliveryResult,
}

fn dispatch_delivery_correlation_id(dispatch_id: &str) -> String {
    format!("dispatch:{dispatch_id}")
}

fn dispatch_delivery_semantic_event_id(dispatch_id: &str) -> String {
    format!("dispatch:{dispatch_id}:notify")
}

pub async fn post_dispatch_message_to_channel_with_delivery(
    client: &reqwest::Client,
    token: &str,
    base_url: &str,
    channel_id: &str,
    message: &str,
    minimal_message: &str,
    dispatch_id: Option<&str>,
) -> Result<DispatchMessagePostOutcome, DispatchMessagePostError> {
    use crate::domain::outbound::policy::DiscordOutboundPolicy;
    use crate::domain::outbound::result::{DeliveryResult, FallbackUsed, first_raw_message_id};
    use crate::domain::outbound::{OutboundIntent, OutboundTargetKey};
    use crate::services::dispatches::http_outbound::HttpOutbound;
    use poise::serenity_prelude::ChannelId;

    let outbound_client =
        HttpOutbound::new(client.clone(), token.to_string(), base_url.to_string());
    let correlation_id = dispatch_id.map(dispatch_delivery_correlation_id);
    let semantic_event_id = dispatch_id.map(dispatch_delivery_semantic_event_id);
    let mut policy = DiscordOutboundPolicy::dispatch_outbox();
    let (delivery_correlation_id, delivery_semantic_event_id) =
        match (correlation_id.as_ref(), semantic_event_id.as_ref()) {
            (Some(correlation_id), Some(semantic_event_id)) => {
                (correlation_id.clone(), semantic_event_id.clone())
            }
            _ => {
                policy = policy.without_idempotency();
                (
                    "dispatch:adhoc".to_string(),
                    "dispatch:adhoc:notify".to_string(),
                )
            }
        };
    let target_channel_id = channel_id
        .parse::<u64>()
        .map(ChannelId::new)
        .map_err(|error| {
            DispatchMessagePostError::new(
                DispatchMessagePostErrorKind::Other,
                format!("invalid dispatch outbound channel id {channel_id}: {error}"),
            )
        })?;
    let outbound_msg = OutboundIntent::new(
        delivery_correlation_id,
        delivery_semantic_event_id,
        message,
        OutboundTargetKey::channel(target_channel_id.get()),
        policy,
    );

    match outbound_client
        .deliver_with_summary(outbound_msg, Some(minimal_message.to_string()))
        .await
    {
        DeliveryResult::Sent { messages, .. } => {
            let message_id = first_raw_message_id(&messages).unwrap_or_default();
            Ok(DispatchMessagePostOutcome {
                message_id: message_id.clone(),
                delivery: DispatchNotifyDeliveryResult {
                    status: "success".to_string(),
                    dispatch_id: dispatch_id.unwrap_or("").to_string(),
                    action: "notify".to_string(),
                    correlation_id,
                    semantic_event_id,
                    target_channel_id: Some(channel_id.to_string()),
                    message_id: Some(message_id),
                    fallback_kind: None,
                    detail: None,
                },
            })
        }
        DeliveryResult::Fallback {
            messages,
            fallback_used,
            ..
        } => {
            let message_id = first_raw_message_id(&messages).unwrap_or_default();
            if matches!(fallback_used, FallbackUsed::MinimalFallback) {
                tracing::warn!(
                    "[dispatch] Message too long for channel {channel_id}; retried with minimal fallback"
                );
            }
            Ok(DispatchMessagePostOutcome {
                message_id: message_id.clone(),
                delivery: DispatchNotifyDeliveryResult {
                    status: "fallback".to_string(),
                    dispatch_id: dispatch_id.unwrap_or("").to_string(),
                    action: "notify".to_string(),
                    correlation_id,
                    semantic_event_id,
                    target_channel_id: Some(channel_id.to_string()),
                    message_id: Some(message_id),
                    fallback_kind: Some(match fallback_used {
                        FallbackUsed::MinimalFallback => "MinimalFallback".to_string(),
                        FallbackUsed::LengthCompacted => "Truncated".to_string(),
                        other => format!("{other:?}"),
                    }),
                    detail: Some("shared outbound API used degraded delivery".to_string()),
                },
            })
        }
        DeliveryResult::Duplicate { .. } => Ok(DispatchMessagePostOutcome {
            message_id: String::new(),
            delivery: DispatchNotifyDeliveryResult {
                status: "duplicate".to_string(),
                dispatch_id: dispatch_id.unwrap_or("").to_string(),
                action: "notify".to_string(),
                correlation_id,
                semantic_event_id,
                target_channel_id: Some(channel_id.to_string()),
                message_id: None,
                fallback_kind: None,
                detail: Some("shared outbound API deduplicated delivery".to_string()),
            },
        }),
        DeliveryResult::Skip { .. } => Err(DispatchMessagePostError::new(
            DispatchMessagePostErrorKind::Other,
            format!("unexpected skip for channel {channel_id}"),
        )),
        DeliveryResult::TransientFailure { reason }
        | DeliveryResult::PermanentFailure { reason }
        | DeliveryResult::ConfirmedMissing { reason } => {
            let kind = if reason.to_ascii_lowercase().contains("base_type_max_length")
                || reason.contains("length")
            {
                DispatchMessagePostErrorKind::MessageTooLong
            } else {
                DispatchMessagePostErrorKind::Other
            };
            Err(DispatchMessagePostError::new(kind, reason))
        }
    }
}

pub(crate) async fn add_thread_member_to_dispatch_thread(
    client: &reqwest::Client,
    token: &str,
    base_url: &str,
    thread_id: &str,
    user_id: u64,
) -> Result<(), String> {
    let thread_info_url = discord_api_url(base_url, &format!("/channels/{thread_id}"));
    let response = client
        .get(&thread_info_url)
        .header("Authorization", format!("Bot {}", token))
        .send()
        .await
        .map_err(|err| format!("failed to inspect thread {thread_id}: {err}"))?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        return Err(format!(
            "failed to inspect thread {thread_id}: {status} {body}"
        ));
    }

    let thread_info = response
        .json::<serde_json::Value>()
        .await
        .map_err(|err| format!("failed to parse thread {thread_id}: {err}"))?;
    let is_archived = thread_info
        .get("thread_metadata")
        .and_then(|metadata| metadata.get("archived"))
        .and_then(|value| value.as_bool())
        .unwrap_or(false);

    if is_archived {
        let response = client
            .patch(&thread_info_url)
            .header("Authorization", format!("Bot {}", token))
            .json(&serde_json::json!({"archived": false}))
            .send()
            .await
            .map_err(|err| format!("failed to unarchive thread {thread_id}: {err}"))?;
        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(format!(
                "failed to unarchive thread {thread_id}: {status} {body}"
            ));
        }
    }

    let member_url = discord_api_url(
        base_url,
        &format!("/channels/{thread_id}/thread-members/{user_id}"),
    );
    let response = client
        .put(&member_url)
        .header("Authorization", format!("Bot {}", token))
        .send()
        .await
        .map_err(|err| format!("failed to add user {user_id} to thread {thread_id}: {err}"))?;

    if response.status().is_success() {
        Ok(())
    } else {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        Err(format!(
            "failed to add user {user_id} to thread {thread_id}: {status} {body}"
        ))
    }
}

pub async fn maybe_add_owner_to_dispatch_thread(
    client: &reqwest::Client,
    token: &str,
    base_url: &str,
    thread_id: &str,
    dispatch_id: &str,
    owner_user_id: Option<u64>,
) {
    let Some(owner_user_id) = owner_user_id else {
        return;
    };

    if let Err(err) =
        add_thread_member_to_dispatch_thread(client, token, base_url, thread_id, owner_user_id)
            .await
    {
        tracing::warn!(
            "[dispatch] Failed to add owner {} to thread {} for dispatch {}: {}",
            owner_user_id,
            thread_id,
            dispatch_id,
            err
        );
    }
}

const SLOT_THREAD_RESET_MESSAGE_LIMIT: u64 = 500;
const SLOT_THREAD_RESET_MAX_AGE_DAYS: i64 = 7;

fn discord_thread_created_at(
    thread_id: &str,
    thread_info: &serde_json::Value,
) -> Option<chrono::DateTime<chrono::Utc>> {
    if let Some(timestamp) = thread_info
        .get("thread_metadata")
        .and_then(|metadata| metadata.get("create_timestamp"))
        .and_then(|value| value.as_str())
    {
        if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(timestamp) {
            return Some(parsed.with_timezone(&chrono::Utc));
        }
    }

    let raw_id = thread_id.parse::<u64>().ok()?;
    let timestamp_ms = (raw_id >> 22) + 1_420_070_400_000;
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(timestamp_ms as i64)
}

pub async fn reset_stale_slot_thread_if_needed(
    transport: &HttpDispatchTransport,
    client: &reqwest::Client,
    token: &str,
    dispatch_id: &str,
    slot_binding: &crate::db::dispatches::SlotThreadBinding,
    exclude_entry_id: Option<&str>,
) -> Result<bool, String> {
    let Some(thread_id) = slot_binding.thread_id.as_deref() else {
        return Ok(false);
    };

    let thread_info_url = discord_api_url(
        &transport.discord_api_base,
        &format!("/channels/{thread_id}"),
    );
    let response = client
        .get(&thread_info_url)
        .header("Authorization", format!("Bot {}", token))
        .send()
        .await
        .map_err(|err| format!("failed to inspect slot thread {thread_id}: {err}"))?;

    if !response.status().is_success() {
        return Ok(false);
    }

    let thread_info = response
        .json::<serde_json::Value>()
        .await
        .map_err(|err| format!("failed to parse slot thread {thread_id}: {err}"))?;
    let total_message_sent = thread_info
        .get("total_message_sent")
        .and_then(|value| value.as_u64())
        .or_else(|| {
            thread_info
                .get("message_count")
                .and_then(|value| value.as_u64())
        })
        .unwrap_or(0);
    let message_limit_hit = total_message_sent > SLOT_THREAD_RESET_MESSAGE_LIMIT;
    let age_limit_hit = discord_thread_created_at(thread_id, &thread_info)
        .map(|created_at| {
            chrono::Utc::now().signed_duration_since(created_at)
                > chrono::Duration::days(SLOT_THREAD_RESET_MAX_AGE_DAYS)
        })
        .unwrap_or(false);

    if !message_limit_hit && !age_limit_hit {
        return Ok(false);
    }

    tracing::info!(
        "[dispatch] resetting stale slot thread before dispatch {}: agent={} slot={} messages={} age_limit_hit={}",
        dispatch_id,
        slot_binding.agent_id,
        slot_binding.slot_index,
        total_message_sent,
        age_limit_hit,
    );
    let pool = transport.pg_pool().ok_or_else(|| {
        format!("postgres pool required while resetting stale slot thread for {dispatch_id}")
    })?;
    crate::services::session_cleanup::run_cleanup::slots::reset_slot_thread_bindings_excluding_pg(
        transport.slot_row_guard,
        pool,
        &slot_binding.agent_id,
        slot_binding.slot_index,
        Some(dispatch_id),
        exclude_entry_id,
    )
    .await?;
    Ok(true)
}

pub async fn archive_duplicate_slot_threads(
    client: &reqwest::Client,
    token: &str,
    discord_api_base: &str,
    pg_pool: Option<&PgPool>,
    expected_parent: u64,
    keep_thread_id: &str,
    candidate_thread_ids: &[String],
) {
    for thread_id in candidate_thread_ids {
        if thread_id == keep_thread_id {
            continue;
        }

        let thread_info_url = discord_api_url(discord_api_base, &format!("/channels/{thread_id}"));
        let response = match client
            .get(&thread_info_url)
            .header("Authorization", format!("Bot {}", token))
            .send()
            .await
        {
            Ok(response) => response,
            Err(err) => {
                tracing::warn!(
                    "[dispatch] Failed to inspect duplicate slot thread {thread_id}: {err}"
                );
                continue;
            }
        };

        if !response.status().is_success() {
            continue;
        }

        let thread_info = match response.json::<serde_json::Value>().await {
            Ok(thread_info) => thread_info,
            Err(err) => {
                tracing::warn!(
                    "[dispatch] Failed to parse duplicate slot thread {thread_id}: {err}"
                );
                continue;
            }
        };

        let parent_id = thread_info
            .get("parent_id")
            .and_then(|value| value.as_str())
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or_default();
        if parent_id != expected_parent {
            continue;
        }

        let already_archived = thread_info
            .get("thread_metadata")
            .and_then(|metadata| metadata.get("archived"))
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if already_archived {
            continue;
        }

        match crate::services::dispatches::thread_archive_defer::should_defer_thread_archive_pg(
            pg_pool, thread_id,
        )
        .await
        {
            Ok(true) => {
                tracing::warn!(
                    "[dispatch] Skipping duplicate slot thread archive for {thread_id}: active turn or fresh inflight still present"
                );
                continue;
            }
            Ok(false) => {}
            Err(err) => {
                tracing::warn!(
                    "[dispatch] Skipping duplicate slot thread archive for {thread_id}: active-check failed: {err}"
                );
                continue;
            }
        }

        match client
            .patch(&thread_info_url)
            .header("Authorization", format!("Bot {}", token))
            .json(&serde_json::json!({"archived": true}))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                tracing::info!("[dispatch] Archived duplicate slot thread {thread_id}");
            }
            Ok(resp) => {
                tracing::warn!(
                    "[dispatch] Failed to archive duplicate slot thread {thread_id}: {}",
                    resp.status()
                );
            }
            Err(err) => {
                tracing::warn!(
                    "[dispatch] Failed to archive duplicate slot thread {thread_id}: {err}"
                );
            }
        }
    }
}

/// Discord delivery side-effects boundary.
/// Keep business rules local and swap transport behavior in tests.
pub trait DispatchTransport: Send + Sync {
    fn pg_pool(&self) -> Option<&PgPool> {
        None
    }

    fn send_dispatch(
        &self,
        agent_id: String,
        title: String,
        card_id: String,
        dispatch_id: String,
    ) -> impl std::future::Future<Output = Result<DispatchNotifyDeliveryResult, String>> + Send;

    fn send_review_followup(
        &self,
        review_dispatch_id: String,
        card_id: String,
        channel_id_num: u64,
        message: String,
        kind: ReviewFollowupKind,
    ) -> impl std::future::Future<Output = Result<(), String>> + Send;
}
