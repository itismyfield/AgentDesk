//! Decision requests as an agent asked them: the immutable question, its options and the hash of
//! the requester's capability. One idempotency key names one request per requester scope.

use sqlx::PgPool;
use uuid::Uuid;

/// One option of a request, in the order it was asked.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct OptionRow {
    pub label: String,
    pub key: Option<String>,
    pub detail: String,
    pub recommendation_percent: Option<i16>,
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
    pub options: &'a [OptionRow],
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
    let request_id = Uuid::new_v4();
    let (logical, target) = (
        new.logical_channel_id.to_string(),
        new.target_channel_id.to_string(),
    );
    let mut tx = pool.begin().await?;
    let inserted = sqlx::query(
        "INSERT INTO decision_requests (request_id, requester_agent_id, logical_channel_id,
             target_channel_id, request_ref, idempotency_key, payload_sha256, capability_sha256,
             title, context)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
         ON CONFLICT (requester_agent_id, logical_channel_id, idempotency_key) DO NOTHING",
    )
    .bind(request_id)
    .bind(new.agent_id)
    .bind(&logical)
    .bind(&target)
    .bind(new.request_ref)
    .bind(new.idempotency_key)
    .bind(new.payload_sha256)
    .bind(new.capability_sha256)
    .bind(new.title)
    .bind(new.context)
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() == 0 {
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
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Stored::Created(request_id))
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
    Activating,
    Open,
    Selected,
    Closed,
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
        "INSERT INTO decision_publications (request_id, forum_id, provider_bot_id, provider_application_id, button_handles)
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT (request_id) DO NOTHING",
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
        "UPDATE decision_publications SET state = $2, forum_thread_id = $3,
             forum_message_id = $4, error = $5 WHERE request_id = $1 AND state = 'posting'",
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

/// A stored request as its requester may read it: no capability and no hash of one.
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
    pub created_at: chrono::DateTime<chrono::Utc>,
    #[sqlx(flatten)]
    #[serde(flatten)]
    pub publication: Publication,
    #[sqlx(skip)]
    pub options: Vec<OptionRow>,
}

/// The request only when `capability_sha256` is the hash it was asked under; a request of
/// another requester reads exactly like one that does not exist.
pub async fn load_owned(
    pool: &PgPool,
    request_id: Uuid,
    capability_sha256: &str,
) -> Result<Option<RequestRow>, sqlx::Error> {
    load(pool, request_id, Some(capability_sha256)).await
}

pub(crate) async fn load(
    pool: &PgPool,
    request_id: Uuid,
    capability_sha256: Option<&str>,
) -> Result<Option<RequestRow>, sqlx::Error> {
    let request: Option<RequestRow> = sqlx::query_as(
        "SELECT r.request_id, r.requester_agent_id AS agent_id, r.logical_channel_id,
                r.target_channel_id, r.request_ref, r.title, r.context, r.created_at,
                COALESCE(p.state, 'pending') AS publication, p.forum_id, p.forum_thread_id,
                p.forum_message_id, p.error AS publication_error
         FROM decision_requests r LEFT JOIN decision_publications p USING (request_id)
         WHERE r.request_id = $1 AND ($2::TEXT IS NULL OR r.capability_sha256 = $2)",
    )
    .bind(request_id)
    .bind(capability_sha256)
    .fetch_optional(pool)
    .await?;
    let Some(mut request) = request else {
        return Ok(None);
    };
    let options: Vec<(String, Option<String>, String, Option<i16>)> = sqlx::query_as(
        "SELECT label, option_key, detail, recommendation_percent FROM decision_options
         WHERE request_id = $1 ORDER BY ordinal",
    )
    .bind(request_id)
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
