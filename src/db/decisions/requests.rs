//! Decision requests as an agent asked them: the immutable question, its options and the hash of
//! the requester's capability. One idempotency key names one request per requester scope.

use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::db::campaigns::NodePhase;

pub const MAX_OPTIONS: usize = 5;
pub const ASKED_LIMIT: usize = 1_400;
pub const REJECT_KEY: &str = "reject";

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct AskedOption {
    pub label: String,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub recommendation_percent: Option<i16>,
}

fn reads_as_ordinal(name: &str) -> bool {
    let digits = name.strip_suffix('번').unwrap_or(name);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

pub fn stored_options(
    asked: &[AskedOption],
    posted_with: &[&str],
) -> Result<Vec<OptionRow>, &'static str> {
    if !(2..=MAX_OPTIONS).contains(&asked.len()) {
        return Err("options_must_be_two_to_five");
    }
    let mut names: Vec<&str> = Vec::new();
    let mut options = Vec::new();
    for option in asked {
        let key = option.key.as_deref().map(str::trim);
        for name in std::iter::once(option.label.trim()).chain(key) {
            if name.is_empty() || reads_as_ordinal(name) || names.contains(&name) {
                return Err("option_names_must_be_distinct_words");
            }
            names.push(name);
        }
        options.push(OptionRow {
            label: option.label.trim().to_string(),
            key: key.map(str::to_string),
            detail: option.detail.clone(),
            recommendation_percent: option.recommendation_percent,
        });
    }
    let percents: Vec<i16> = (options.iter())
        .filter_map(|option| option.recommendation_percent)
        .collect();
    let whole = percents.len() == options.len()
        && percents.iter().all(|percent| (0..=100).contains(percent))
        && percents.iter().sum::<i16>() == 100;
    if !percents.is_empty() && !whole {
        return Err("recommendation_must_cover_every_option_and_sum_to_100");
    }
    let said = asked
        .iter()
        .flat_map(|o| [o.label.as_str(), o.detail.as_str()]);
    let units = |text: &str| text.encode_utf16().count();
    if said
        .chain(posted_with.iter().copied())
        .map(units)
        .sum::<usize>()
        > ASKED_LIMIT
    {
        return Err("decision_post_too_long");
    }
    Ok(options)
}

/// One option of a request, in the order it was asked.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct OptionRow {
    pub label: String,
    pub key: Option<String>,
    pub detail: String,
    pub recommendation_percent: Option<i16>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Image {
    pub filename: String,
    pub caption: Option<String>,
    pub place: Option<String>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct CampaignWait {
    pub campaign_id: String,
    pub node_id: String,
    pub phase: NodePhase,
    pub head_sha: String,
    pub attempt: u32,
    pub approve: String,
}

/// What an ask stores. The capability is only ever its hash here.
pub struct NewRequest<'a> {
    pub agent_id: &'a str,
    pub logical_channel_id: u64,
    pub target_channel_id: u64,
    pub request_ref: &'a str,
    pub idempotency_key: &'a str,
    pub payload_sha256: &'a str,
    pub capability_sha256: &'a str,
    pub title: &'a str,
    pub context: &'a str,
    pub images: &'a [Image],
    pub uploads: &'a [Vec<u8>],
    pub options: &'a [OptionRow],
    pub record_only: bool,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    pub campaign_wait: Option<&'a CampaignWait>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Stored {
    Created(Uuid),
    /// The same key, payload and capability asked before: that request.
    Same(Uuid, Publication),
    /// The key is held by another payload or another capability.
    Conflict,
}

/// Stores the request and its options in one transaction, once per idempotency key.
pub async fn create_once(pool: &PgPool, new: &NewRequest<'_>) -> Result<Stored, sqlx::Error> {
    let logical = new.logical_channel_id.to_string();
    let mut tx = pool.begin().await?;
    let created = create_on_tx(&mut tx, new).await?;
    let Some(request_id) = created else {
        tx.rollback().await?;
        let held: Option<HeldRequest> = sqlx::query_as(
            "SELECT r.request_id, r.payload_sha256, r.capability_sha256,
                    COALESCE(p.state, 'pending') AS publication, p.forum_id, p.forum_thread_id,
                    p.forum_message_id, p.error AS publication_error
             FROM decision_requests r LEFT JOIN decision_publications p USING (request_id)
             WHERE r.requester_agent_id = $1 AND r.logical_channel_id = $2 AND r.idempotency_key = $3",
        )
        .bind(new.agent_id)
        .bind(&logical)
        .bind(new.idempotency_key)
        .fetch_optional(pool)
        .await?;
        return Ok(match held {
            Some(row)
                if row.payload_sha256 == new.payload_sha256
                    && row.capability_sha256 == new.capability_sha256 =>
            {
                Stored::Same(row.request_id, row.publication)
            }
            _ => Stored::Conflict,
        });
    };
    tx.commit().await?;
    Ok(Stored::Created(request_id))
}

pub async fn create_on_tx(
    tx: &mut Transaction<'_, Postgres>,
    new: &NewRequest<'_>,
) -> Result<Option<Uuid>, sqlx::Error> {
    let request_id = Uuid::new_v4();
    let inserted = sqlx::query(
        "INSERT INTO decision_requests (request_id, requester_agent_id, logical_channel_id,
             target_channel_id, request_ref, idempotency_key, payload_sha256, capability_sha256,
             title, context, record_only, images, uploads, expires_at,
             campaign_wait)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
         ON CONFLICT (requester_agent_id, logical_channel_id, idempotency_key) DO NOTHING",
    )
    .bind(request_id)
    .bind(new.agent_id)
    .bind(new.logical_channel_id.to_string())
    .bind(new.target_channel_id.to_string())
    .bind(new.request_ref)
    .bind(new.idempotency_key)
    .bind(new.payload_sha256)
    .bind(new.capability_sha256)
    .bind(new.title)
    .bind(new.context)
    .bind(new.record_only)
    .bind(sqlx::types::Json(new.images))
    .bind(new.uploads)
    .bind(new.expires_at)
    .bind(new.campaign_wait.map(sqlx::types::Json))
    .execute(&mut **tx)
    .await?;
    if inserted.rows_affected() == 0 {
        return Ok(None);
    }
    for (index, option) in new.options.iter().enumerate() {
        sqlx::query(
            "INSERT INTO decision_options (request_id, ordinal, label, option_key, detail,
                 recommendation_percent)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(request_id)
        .bind(index as i16 + 1)
        .bind(&option.label)
        .bind(&option.key)
        .bind(&option.detail)
        .bind(option.recommendation_percent)
        .execute(&mut **tx)
        .await?;
    }
    Ok(Some(request_id))
}

#[derive(sqlx::FromRow)]
struct HeldRequest {
    request_id: Uuid,
    payload_sha256: String,
    capability_sha256: String,
    #[sqlx(flatten)]
    publication: Publication,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum PublicationState {
    #[default]
    Pending,
    Posting,
    Disabled,
    PostFailed,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, sqlx::FromRow)]
pub struct Publication {
    pub publication: PublicationState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forum_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forum_thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forum_message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publication_error: Option<String>,
}

/// Only the caller that inserted the journal may send the first starter POST. The destination
/// and author stay pinned for reconciliation even if the category mapping or bot changes.
pub async fn begin_publication(
    pool: &PgPool,
    request_id: Uuid,
    forum_id: u64,
    provider_bot_id: u64,
    provider_application_id: u64,
    button_handles: &[String],
) -> Result<bool, sqlx::Error> {
    let inserted = sqlx::query(
        "INSERT INTO decision_publications (request_id, forum_id, provider_bot_id,
             provider_application_id, button_handles)
         SELECT request_id, $2, $3, $4, $5 FROM decision_requests
         WHERE request_id = $1 AND closed_at IS NULL FOR SHARE
         ON CONFLICT (request_id) DO NOTHING",
    )
    .bind(request_id)
    .bind(forum_id.to_string())
    .bind(provider_bot_id.to_string())
    .bind(provider_application_id.to_string())
    .bind(button_handles)
    .execute(pool)
    .await?;
    Ok(inserted.rows_affected() == 1)
}

pub enum PublicationOutcome<'a> {
    Disabled {
        thread_id: u64,
        message_id: u64,
    },
    /// Discord definitively rejected the POST. An unknown result leaves the journal posting.
    Rejected(&'a str),
}

/// Records a confirmed outcome without overwriting a previously recorded receipt.
pub async fn settle_publication(
    pool: &PgPool,
    request_id: Uuid,
    outcome: PublicationOutcome<'_>,
) -> Result<bool, sqlx::Error> {
    let (state, thread, message, error) = match outcome {
        PublicationOutcome::Disabled {
            thread_id,
            message_id,
        } => (
            "disabled",
            Some(thread_id.to_string()),
            Some(message_id.to_string()),
            None,
        ),
        PublicationOutcome::Rejected(error) => ("post_failed", None, None, Some(error)),
    };
    let updated = sqlx::query(
        "WITH receipt AS (UPDATE decision_publications SET state = $2, forum_thread_id = $3,
             forum_message_id = $4, error = $5 WHERE request_id = $1 AND state = 'posting'
         RETURNING request_id)
         UPDATE decision_requests SET uploads = '{}' WHERE request_id IN (SELECT request_id FROM receipt)",
    )
    .bind(request_id)
    .bind(state)
    .bind(thread)
    .bind(message)
    .bind(error)
    .execute(pool)
    .await?;
    Ok(updated.rows_affected() == 1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum Lifecycle {
    Open,
    Selecting,
    Closed,
}

#[derive(Clone, Debug, serde::Serialize, sqlx::FromRow)]
pub struct RequestRow {
    pub request_id: Uuid,
    pub agent_id: String,
    pub logical_channel_id: String,
    pub target_channel_id: String,
    #[serde(rename = "ref")]
    pub request_ref: String,
    pub title: String,
    pub context: String,
    pub record_only: bool,
    pub created_at: chrono::DateTime<chrono::Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    #[sqlx(flatten)]
    #[serde(flatten)]
    pub publication: Publication,
    pub lifecycle: Lifecycle,
    pub selected_option: Option<i16>,
    pub selected_at: Option<chrono::DateTime<chrono::Utc>>,
    pub delivery: Option<String>,
    pub delivery_detail: Option<String>,
    pub opinions: serde_json::Value,
    pub closed_at: Option<chrono::DateTime<chrono::Utc>>,
    pub conclusion: Option<String>,
    pub moderated_at: Option<chrono::DateTime<chrono::Utc>>,
    pub moderation_error: Option<String>,
    #[sqlx(skip)]
    pub options: Vec<OptionRow>,
    #[serde(skip)]
    #[sqlx(json)]
    pub images: Vec<Image>,
    #[serde(skip)]
    pub uploads: Vec<Vec<u8>>,
    #[serde(skip)]
    pub provider_bot_id: Option<String>,
    #[serde(skip)]
    pub provider_application_id: Option<String>,
    #[serde(skip)]
    pub button_handles: Vec<String>,
    #[serde(skip)]
    pub rendered: Option<String>,
    #[serde(skip)]
    pub scan_cursor: Option<String>,
    #[serde(skip)]
    pub scan_due: bool,
    #[serde(skip)]
    pub moderation_due: bool,
}

/// The request only when `capability_sha256` is the hash it was asked under; a request of
/// another requester reads exactly like one that does not exist.
pub async fn load_owned(
    pool: &PgPool,
    request_id: Uuid,
    capability_sha256: &str,
) -> Result<Option<RequestRow>, sqlx::Error> {
    read(pool, (Some(request_id), Some(capability_sha256), None)).await
}

pub async fn load(pool: &PgPool, request_id: Uuid) -> Result<Option<RequestRow>, sqlx::Error> {
    read(pool, (Some(request_id), None, None)).await
}

pub async fn of_thread(pool: &PgPool, thread: u64) -> Result<Option<RequestRow>, sqlx::Error> {
    read(pool, (None, None, Some(thread))).await
}

async fn read(
    pool: &PgPool,
    (request_id, capability_sha256, thread): (Option<Uuid>, Option<&str>, Option<u64>),
) -> Result<Option<RequestRow>, sqlx::Error> {
    let request: Option<RequestRow> = sqlx::query_as(
        "SELECT r.request_id, r.requester_agent_id AS agent_id, r.logical_channel_id,
                r.target_channel_id, r.request_ref, r.title, r.context, r.images, r.uploads, r.record_only, r.created_at,
                r.expires_at, r.closed_at, r.conclusion, COALESCE(p.state, 'pending') AS publication, p.forum_id,
                p.forum_thread_id, p.forum_message_id, p.error AS publication_error,
                p.provider_bot_id, p.provider_application_id, p.rendered, p.scan_cursor,
                p.moderated_at, p.moderation_error,
                COALESCE(p.button_handles, '{}') AS button_handles,
                COALESCE(p.scanned_at < NOW() - INTERVAL '60 seconds', TRUE) AS scan_due,
                COALESCE(p.moderation_tried_at < NOW() - INTERVAL '10 minutes', TRUE)
                    AS moderation_due,
                CASE WHEN r.closed_at IS NOT NULL
                          OR a.state IN ('delivered', 'failed', 'unknown_closed')
                          OR (r.record_only AND s.event_id IS NOT NULL) THEN 'closed'
                     WHEN s.event_id IS NOT NULL THEN 'selecting'
                     ELSE 'open' END AS lifecycle,
                s.option_ordinal AS selected_option, s.created_at AS selected_at,
                a.state AS delivery, a.detail AS delivery_detail,
                (SELECT COALESCE(jsonb_agg(jsonb_strip_nulls(jsonb_build_object(
                            'message_id', o.source_message_id, 'delivery', w.state,
                            'text', CASE WHEN r.record_only THEN o.pending_text END))
                            ORDER BY o.admission_sequence), '[]')
                 FROM decision_input_events o LEFT JOIN decision_delivery_attempts w USING (event_id)
                 WHERE o.request_id = r.request_id AND o.kind = 'opinion') AS opinions
         FROM decision_requests r
         LEFT JOIN decision_publications p USING (request_id)
         LEFT JOIN decision_input_events s
                ON s.request_id = r.request_id AND s.kind = 'selection'
         LEFT JOIN decision_delivery_attempts a ON a.event_id = s.event_id
         WHERE ($1::UUID IS NULL OR r.request_id = $1)
           AND ($2::TEXT IS NULL OR r.capability_sha256 = $2)
           AND ($3::TEXT IS NULL OR p.forum_thread_id = $3)",
    )
    .bind(request_id)
    .bind(capability_sha256)
    .bind(thread.map(|id| id.to_string()))
    .fetch_optional(pool)
    .await?;
    let Some(mut request) = request else {
        return Ok(None);
    };
    let options: Vec<(String, Option<String>, String, Option<i16>)> = sqlx::query_as(
        "SELECT label, option_key, detail, recommendation_percent FROM decision_options
         WHERE request_id = $1 ORDER BY ordinal",
    )
    .bind(request.request_id)
    .fetch_all(pool)
    .await?;
    let option = |(label, key, detail, recommendation_percent)| OptionRow {
        label,
        key,
        detail,
        recommendation_percent,
    };
    request.options = options.into_iter().map(option).collect();
    Ok(Some(request))
}
