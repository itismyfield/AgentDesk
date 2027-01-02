use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::db::campaigns::NodePhase;
use crate::domain::decision_options::OptionRow;

use super::discussion::related_joins;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "DecisionImage"))]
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

#[derive(Clone, Copy, Default, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum Scope {
    #[default]
    Forum,
    Dm,
}

#[derive(Default)]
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
    pub multiple: bool,
    pub record_only: bool,
    pub expires_at: Option<DateTime<Utc>>,
    pub campaign_wait: Option<&'a CampaignWait>,
    pub recipient: Option<&'a str>,
    pub scope: Scope,
    pub stage_run_id: Option<Uuid>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Stored {
    Created(Uuid),
    Same(Uuid, Box<Publication>),
    Conflict,
}

pub async fn store_once(
    tx: &mut Transaction<'_, Postgres>,
    new: &NewRequest<'_>,
) -> Result<Stored, sqlx::Error> {
    if let Some(request_id) = create_on_tx(tx, new).await? {
        return Ok(Stored::Created(request_id));
    }
    let held: Option<HeldRequest> = sqlx::query_as(
        "SELECT r.request_id, r.payload_sha256, r.capability_sha256,
                COALESCE(p.state, 'pending') AS publication, p.forum_id, p.forum_thread_id,
                p.forum_message_id, p.error AS publication_error, p.dm_error, p.forum_error, p.dm_state, p.forum_state, f.guild_id
         FROM decision_requests r JOIN decision_publication_status p USING (request_id)
         LEFT JOIN decision_forums f ON f.forum_id = p.forum_id
         WHERE r.requester_agent_id = $1 AND r.logical_channel_id = $2 AND r.idempotency_key = $3",
    )
    .bind(new.agent_id)
    .bind(new.logical_channel_id.to_string())
    .bind(new.idempotency_key)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(match held {
        Some(row)
            if row.payload_sha256 == new.payload_sha256
                && row.capability_sha256 == new.capability_sha256 =>
        {
            Stored::Same(row.request_id, Box::new(row.publication))
        }
        _ => Stored::Conflict,
    })
}

pub async fn create_on_tx(
    tx: &mut Transaction<'_, Postgres>,
    new: &NewRequest<'_>,
) -> Result<Option<Uuid>, sqlx::Error> {
    let request_id = Uuid::new_v4();
    let inserted = sqlx::query(
        "INSERT INTO decision_requests (request_id, requester_agent_id, logical_channel_id,
             target_channel_id, request_ref, idempotency_key, payload_sha256, capability_sha256,
             title, context, record_only, images, uploads, expires_at, campaign_wait,
             recipient_user_id, stage_run_id, multiple, scope)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19)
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
    .bind(new.recipient)
    .bind(new.stage_run_id)
    .bind(new.multiple)
    .bind(new.scope)
    .execute(&mut **tx)
    .await?;
    if inserted.rows_affected() == 0 {
        return Ok(None);
    }
    for (index, option) in new.options.iter().enumerate() {
        sqlx::query(
            "INSERT INTO decision_options (request_id, ordinal, label, option_key, detail,
                 recommendation_percent, recommended)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(request_id)
        .bind(index as i16 + 1)
        .bind(&option.label)
        .bind(&option.key)
        .bind(&option.detail)
        .bind(option.recommendation_percent)
        .bind(option.recommended)
        .execute(&mut **tx)
        .await?;
    }
    Ok(Some(request_id))
}

pub async fn fill_recommendation(
    pool: &PgPool,
    id: Uuid,
    values: &[i16],
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "WITH filled AS (
            UPDATE decision_options o SET recommendation_percent = p.value
            FROM unnest($2::smallint[]) WITH ORDINALITY AS p(value, ordinal)
            WHERE o.request_id = $1 AND o.ordinal = p.ordinal AND o.recommendation_percent IS NULL
            RETURNING o.request_id)
         UPDATE decision_publications SET moderated_at = NULL
         WHERE request_id IN (SELECT request_id FROM filled)",
    )
    .bind(id)
    .bind(values)
    .execute(pool)
    .await
    .map(drop)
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
    #[serde(rename = "published")]
    Disabled,
    PostFailed,
}

fn shown_state<S: serde::Serializer>(state: &Option<String>, to: S) -> Result<S::Ok, S::Error> {
    let shown = state.as_deref().map(|state| match state {
        "disabled" => "published",
        other => other,
    });
    serde::Serialize::serialize(&shown, to)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, sqlx::FromRow)]
pub struct Publication {
    pub publication: PublicationState,
    #[serde(skip)]
    pub guild_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forum_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forum_thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forum_message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publication_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dm_error: Option<String>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "shown_state"
    )]
    pub dm_state: Option<String>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "shown_state"
    )]
    pub forum_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forum_error: Option<String>,
}

pub async fn begin_publication(
    pool: &PgPool,
    request_id: Uuid,
    forum_id: u64,
    provider_bot_id: u64,
    provider_application_id: u64,
    button_handles: &[String],
) -> Result<bool, sqlx::Error> {
    claim(
        pool,
        request_id,
        Some(forum_id),
        None,
        (provider_bot_id, provider_application_id),
        button_handles,
    )
    .await
}

pub async fn claim(
    pool: &PgPool,
    request_id: Uuid,
    forum: Option<u64>,
    dm: Option<u64>,
    (bot, app): (u64, u64),
    handles: &[String],
) -> Result<bool, sqlx::Error> {
    claim_inner(
        pool,
        request_id,
        forum,
        dm,
        (bot, app),
        handles,
        (None, false),
    )
    .await
}

pub async fn claim_display(
    pool: &PgPool,
    request_id: Uuid,
    forum: Option<u64>,
    dm: Option<u64>,
    identity: (u64, u64),
    handles: &[String],
    (agent_name, quiet): (&str, bool),
) -> Result<bool, sqlx::Error> {
    claim_inner(
        pool,
        request_id,
        forum,
        dm,
        identity,
        handles,
        (Some(agent_name), quiet),
    )
    .await
}

async fn claim_inner(
    pool: &PgPool,
    request_id: Uuid,
    forum: Option<u64>,
    dm: Option<u64>,
    (bot, app): (u64, u64),
    handles: &[String],
    (agent_name, quiet): (Option<&str>, bool),
) -> Result<bool, sqlx::Error> {
    let place = if forum.is_some() { "forum" } else { "dm" };
    let rejected = dm.is_none() && forum.is_none();
    let mut tx = pool.begin().await?;
    let inserted = sqlx::query(concat!(
        "INSERT INTO decision_publications (request_id, forum_id, provider_bot_id,
             provider_application_id, button_handles, place, dm_channel_id, state, error, display)
         SELECT r.request_id, $2, $3, $4, $5, $6, $7,
                CASE WHEN $8 THEN 'post_failed' ELSE 'posting' END,
                CASE WHEN $8 THEN 'decision_dm_forbidden' END,
                CASE WHEN $9::TEXT IS NOT NULL THEN jsonb_build_object(
                    'version', 2, 'agent_name', COALESCE(NULLIF(btrim($9),''),r.requester_agent_id),
                    'project_id', display_project.id, 'project_name', NULLIF(btrim(display_project.name),''),
                    'item_title', CASE WHEN display_project.id IS NOT NULL THEN NULLIF(btrim(display_item.title),'') END,
                    'quiet', $10::BOOLEAN) END
         FROM decision_requests r ", related_joins!(), "
         WHERE r.request_id = $1 AND r.closed_at IS NULL
              AND r.scope = $6 AND (r.expires_at IS NULL OR r.expires_at > clock_timestamp()) FOR UPDATE OF r
         ON CONFLICT (request_id, place) DO NOTHING"
    ))
    .bind(request_id)
    .bind(forum.map(|id| id.to_string()))
    .bind(bot.to_string())
    .bind(app.to_string())
    .bind(handles)
    .bind(place)
    .bind(dm.map(|id| id.to_string()))
    .bind(rejected)
    .bind(agent_name)
    .bind(quiet)
    .execute(&mut *tx)
    .await?;
    if rejected {
        discard_uploads(&mut tx, request_id).await?;
    }
    tx.commit().await?;
    Ok(inserted.rows_affected() == 1)
}

pub async fn omit_rejected_project_images(
    pool: &PgPool,
    id: Uuid,
    place: &str,
    handles: &[String],
    notice: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE decision_requests r SET images='[]', uploads='{}', context=r.context || chr(10) || $4
         WHERE r.request_id=$1 AND r.stage_run_id IS NOT NULL AND r.scope=$2
           AND r.closed_at IS NULL AND (r.expires_at IS NULL OR r.expires_at > clock_timestamp())
           AND r.images <> '[]' AND cardinality(r.uploads)>0
           AND EXISTS (SELECT 1 FROM decision_publications p WHERE p.request_id=r.request_id
                       AND p.place=$2 AND p.state='posting' AND p.button_handles=$3)
         RETURNING r.context",
    )
    .bind(id)
    .bind(place)
    .bind(handles)
    .bind(notice)
    .fetch_optional(pool)
    .await
}

pub enum PublicationOutcome<'a> {
    Disabled { thread_id: u64, message_id: u64 },
    Rejected(&'a str),
}

pub async fn settle_publication(
    pool: &PgPool,
    request_id: Uuid,
    outcome: PublicationOutcome<'_>,
) -> Result<bool, sqlx::Error> {
    settle_place(pool, request_id, "forum", outcome).await
}

pub async fn settle_place(
    pool: &PgPool,
    request_id: Uuid,
    place: &str,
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
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT request_id FROM decision_requests WHERE request_id=$1 FOR UPDATE")
        .bind(request_id)
        .execute(&mut *tx)
        .await?;
    let updated = sqlx::query(
        "UPDATE decision_publications SET state=$2,
             forum_thread_id=CASE WHEN place='forum' THEN $3::TEXT END,
             forum_message_id=CASE WHEN place='forum' THEN $4::TEXT END,
             dm_message_id=CASE WHEN place='dm' THEN $4::TEXT END,
             error=$5, scan_cursor=NULL
         WHERE request_id=$1 AND state='posting' AND place=$6",
    )
    .bind(request_id)
    .bind(state)
    .bind(thread)
    .bind(message)
    .bind(error)
    .bind(place)
    .execute(&mut *tx)
    .await?;
    discard_uploads(&mut tx, request_id).await?;
    tx.commit().await?;
    Ok(updated.rows_affected() == 1)
}

async fn discard_uploads(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE decision_requests r SET uploads='{}' WHERE request_id=$1
       AND cardinality(uploads)>0
       AND EXISTS (SELECT FROM decision_publications p WHERE p.request_id=r.request_id)
       AND NOT EXISTS (SELECT FROM decision_publications p
                       WHERE p.request_id=r.request_id AND p.state='posting')",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?;
    finish_removed(tx, id).await
}

pub(super) async fn finish_removed(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "WITH choice AS (SELECT EXISTS (SELECT 1 FROM decision_input_events
             WHERE request_id = $1 AND kind = 'selection') AS selected)
         UPDATE decision_requests SET forum_deleted_at = NOW(),
             closed_at = COALESCE(closed_at, CASE WHEN NOT selected THEN NOW() END),
             conclusion = COALESCE(conclusion, CASE WHEN NOT selected THEN 'Discord 결정 글 삭제' END)
         FROM choice WHERE request_id = $1 AND forum_deleted_at IS NULL
           AND EXISTS (SELECT FROM decision_publications WHERE request_id=$1 AND deleted_at IS NOT NULL)
           AND NOT EXISTS (SELECT FROM decision_publications p WHERE p.request_id = $1
                           AND p.deleted_at IS NULL AND p.state <> 'post_failed')",
    )
    .bind(id)
    .execute(&mut **tx)
    .await.map(drop)
}

pub async fn dm_absent(pool: &PgPool, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("WITH first AS (UPDATE decision_publications SET scan_cursor=dm_channel_id, scanned_at=NOW()
        WHERE request_id=$1 AND place='dm' AND state='posting' AND scan_cursor IS NULL)
        DELETE FROM decision_publications WHERE request_id=$1 AND place='dm' AND state='posting'
          AND scan_cursor IS NOT NULL AND scanned_at < NOW() - INTERVAL '60 seconds'
          AND EXISTS (SELECT FROM decision_requests r WHERE r.request_id=$1 AND r.scope<>'both')")
        .bind(id).execute(pool).await.map(drop)
}

pub async fn withdraw_unposted(pool: &PgPool, request_id: Uuid) -> Result<bool, sqlx::Error> {
    let withdrawn = sqlx::query(
        "WITH absent_once AS (UPDATE decision_publications SET scan_cursor = forum_id
             WHERE request_id = $1 AND place='forum' AND state = 'posting' AND scan_cursor IS NULL)
         DELETE FROM decision_publications p USING decision_requests r WHERE p.request_id = $1
           AND p.place='forum' AND p.state = 'posting' AND p.scan_cursor IS NOT NULL AND r.request_id = $1 AND r.closed_at IS NULL AND r.scope <> 'both'",
    )
    .bind(request_id)
    .execute(pool)
    .await?;
    Ok(withdrawn.rows_affected() == 1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "DecisionLifecycle"))]
pub enum Lifecycle {
    Open,
    Selecting,
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DisplaySnapshot {
    pub version: i32,
    pub agent_name: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub item_title: Option<String>,
    pub quiet: bool,
}

pub fn agent_name(config: Option<&crate::config::Config>, id: &str) -> String {
    config
        .and_then(|c| c.agents.iter().find(|a| a.id == id))
        .and_then(|a| {
            [a.name_ko.as_deref().unwrap_or_default(), a.name.as_str()]
                .into_iter()
                .map(str::trim)
                .find(|name| !name.is_empty())
        })
        .unwrap_or(id)
        .to_string()
}

#[derive(Clone, Debug, serde::Serialize, sqlx::FromRow)]
pub struct RequestRow {
    pub scope: String,
    #[serde(skip)]
    pub place: String,
    #[serde(skip)]
    pub dm_channel_id: Option<String>,
    #[serde(skip)]
    pub dm_message_id: Option<String>,
    pub request_id: Uuid,
    pub agent_id: String,
    #[serde(skip)]
    pub display: Option<sqlx::types::Json<DisplaySnapshot>>,
    #[serde(skip)]
    pub related_project: bool,
    #[serde(skip)]
    pub project_id: Option<String>,
    #[serde(skip)]
    pub project_name: Option<String>,
    #[serde(skip)]
    pub item_title: Option<String>,
    #[serde(skip)]
    pub workspace_id: Option<String>,
    pub logical_channel_id: String,
    pub target_channel_id: String,
    #[serde(rename = "ref")]
    pub request_ref: String,
    pub title: String,
    pub context: String,
    #[serde(skip)]
    pub work_digest: Option<String>,
    #[serde(skip)]
    pub work_owner: Option<String>,
    #[serde(skip)]
    pub work_provider: Option<String>,
    pub record_only: bool,
    pub multiple: bool,
    pub created_at: chrono::DateTime<chrono::Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipient: Option<String>,
    #[sqlx(flatten)]
    #[serde(flatten)]
    pub publication: Publication,
    pub lifecycle: Lifecycle,
    pub selected_option: Option<i16>,
    pub selected_options: Option<Vec<i16>>,
    pub selected_at: Option<chrono::DateTime<chrono::Utc>>,
    pub delivery: Option<String>,
    pub delivery_detail: Option<String>,
    pub opinions: serde_json::Value,
    pub closed_at: Option<chrono::DateTime<chrono::Utc>>,
    pub conclusion: Option<String>,
    pub moderated_at: Option<chrono::DateTime<chrono::Utc>>,
    pub moderation_error: Option<String>,
    #[sqlx(json)]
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
    pub draft: Vec<i16>,
    #[serde(skip)]
    pub rendered: Option<String>,
    #[serde(skip)]
    pub post_deleted: bool,
    #[serde(skip)]
    pub scan_cursor: Option<String>,
    #[serde(skip)]
    pub scan_due: bool,
    #[serde(skip)]
    pub moderation_due: bool,
}

pub async fn load_owned(
    pool: &PgPool,
    request_id: Uuid,
    capability_sha256: &str,
) -> Result<Option<RequestRow>, sqlx::Error> {
    read(pool, Some(request_id), Some(capability_sha256), None, None).await
}

pub async fn load(pool: &PgPool, request_id: Uuid) -> Result<Option<RequestRow>, sqlx::Error> {
    read(pool, Some(request_id), None, None, None).await
}

pub async fn of_thread(pool: &PgPool, thread: u64) -> Result<Option<RequestRow>, sqlx::Error> {
    read(pool, None, None, Some(thread), Some("forum")).await
}

pub async fn load_place(
    pool: &PgPool,
    id: Uuid,
    place: &str,
) -> Result<Option<RequestRow>, sqlx::Error> {
    read(pool, Some(id), None, None, Some(place)).await
}

pub async fn of_dm(
    pool: &PgPool,
    channel: u64,
    message: u64,
) -> Result<Option<RequestRow>, sqlx::Error> {
    let id = sqlx::query_scalar(
        "SELECT request_id FROM decision_publications
        WHERE dm_channel_id=$1 AND dm_message_id=$2 AND deleted_at IS NULL",
    )
    .bind(channel.to_string())
    .bind(message.to_string())
    .fetch_optional(pool)
    .await?;
    match id {
        Some(id) => load_place(pool, id, "dm").await,
        None => Ok(None),
    }
}

macro_rules! lifecycle {
    () => {
        "CASE WHEN r.closed_at IS NOT NULL
                          OR a.state IN ('delivered', 'failed', 'unknown_closed')
                          OR (r.record_only AND s.event_id IS NOT NULL) THEN 'closed'
                     WHEN s.event_id IS NOT NULL THEN 'selecting'
                     ELSE 'open' END AS lifecycle"
    };
}
pub(super) use lifecycle;

async fn read(
    pool: &PgPool,
    request_id: Option<Uuid>,
    capability_sha256: Option<&str>,
    thread: Option<u64>,
    place: Option<&str>,
) -> Result<Option<RequestRow>, sqlx::Error> {
    sqlx::query_as(concat!(
        "SELECT r.request_id, r.requester_agent_id AS agent_id, r.logical_channel_id,
                r.target_channel_id, r.request_ref, r.title, COALESCE(w.request_text,r.context) AS context,
                p.display, (r.stage_run_id IS NOT NULL OR display_review.project_id IS NOT NULL) AS related_project,
                display_project.id AS project_id, NULLIF(btrim(display_project.name),'') AS project_name,
                CASE WHEN display_project.id IS NOT NULL THEN NULLIF(btrim(display_item.title),'') END AS item_title,
                display_project.workspace_id,
                w.input_digest AS work_digest,w.work_owner,w.work_provider,r.images, r.uploads, r.record_only, r.multiple, r.created_at, r.expires_at,
                r.recipient_user_id AS recipient,
                r.closed_at, r.conclusion, r.scope, COALESCE($4, q.preferred) AS place, p.dm_channel_id, p.dm_message_id,
                CASE WHEN $4::TEXT IS NULL THEN q.state ELSE COALESCE(p.state, 'pending') END AS publication,
                q.forum_id, q.forum_thread_id, q.forum_message_id,
                q.error AS publication_error, q.dm_error, q.forum_error, q.dm_state, q.forum_state, f.guild_id,
                p.provider_bot_id, p.provider_application_id, p.rendered, p.scan_cursor,
                p.moderated_at, p.moderation_error, (p.deleted_at IS NOT NULL OR r.forum_deleted_at IS NOT NULL) AS post_deleted,
                COALESCE(p.button_handles, '{}') AS button_handles, COALESCE(p.draft, '{}') AS draft,
                COALESCE(p.scanned_at < NOW() - INTERVAL '60 seconds', TRUE) AS scan_due,
                CASE WHEN p.moderation_tried_at IS NULL THEN TRUE
                     WHEN p.moderation_error IS NOT NULL THEN p.moderation_tried_at < NOW() - INTERVAL '10 minutes'
                     ELSE a.state IS NULL OR a.state NOT IN ('may_have_sent', 'closing') END AS moderation_due,
                ",
        lifecycle!(),
        ",
                CASE WHEN NOT r.multiple THEN s.option_ordinals[1] END AS selected_option,
                s.option_ordinals AS selected_options, s.created_at AS selected_at,
                a.state AS delivery, a.detail AS delivery_detail,
                (SELECT COALESCE(jsonb_agg(jsonb_strip_nulls(jsonb_build_object(
                            'message_id', o.source_message_id, 'delivery', w.state,
                            'text', CASE WHEN r.record_only THEN o.pending_text END))
                            ORDER BY o.admission_sequence), '[]')
                 FROM decision_input_events o LEFT JOIN decision_delivery_attempts w USING (event_id)
                 WHERE o.request_id = r.request_id AND o.kind = 'opinion') AS opinions,
                (SELECT COALESCE(jsonb_agg(jsonb_build_object(
                            'label', o.label, 'key', o.option_key, 'detail', o.detail,
                            'recommendation_percent', o.recommendation_percent,
                            'recommended', o.recommended) ORDER BY o.ordinal), '[]')
                 FROM decision_options o WHERE o.request_id = r.request_id) AS options
         FROM decision_requests r
         JOIN decision_publication_status q USING (request_id)
         LEFT JOIN decision_publications p ON p.request_id=r.request_id AND p.place=COALESCE($4,q.preferred)
         LEFT JOIN decision_forums f ON f.forum_id = q.forum_id
         LEFT JOIN remote_agent_requests w ON w.work_decision=r.request_id
         LEFT JOIN decision_input_events s
                ON s.request_id = r.request_id AND s.kind = 'selection'
         LEFT JOIN decision_delivery_attempts a ON a.event_id = s.event_id ", related_joins!(), "
         WHERE ($1::UUID IS NULL OR r.request_id = $1)
           AND ($2::TEXT IS NULL OR r.capability_sha256 = $2)
           AND ($3::TEXT IS NULL OR p.forum_thread_id = $3)"
    ))
    .bind(request_id)
    .bind(capability_sha256)
    .bind(thread.map(|id| id.to_string()))
    .bind(place)
    .fetch_optional(pool)
    .await
}
