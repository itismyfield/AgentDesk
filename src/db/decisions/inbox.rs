use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{FromRow, PgPool, Row};
use uuid::Uuid;

use super::discussion::related_joins;
use super::requests::{Image, Lifecycle, agent_name, lifecycle};

#[derive(Clone, Debug, serde::Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "DecisionSelection"))]
pub struct Selection {
    ordinal: Option<i16>,
    pub ordinals: Vec<i16>,
    label: Option<String>,
    selected_at: DateTime<Utc>,
    selected_by: String,
    source: String,
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(transparent)]
pub struct Chosen(pub Option<Selection>);

impl<'r> FromRow<'r, PgRow> for Chosen {
    fn from_row(row: &'r PgRow) -> Result<Self, sqlx::Error> {
        let Some(ordinals) = row.try_get("selected_ordinals")? else {
            return Ok(Self(None));
        };
        Ok(Self(Some(Selection {
            ordinal: row.try_get("selected_ordinal")?,
            ordinals,
            label: row.try_get("selected_label")?,
            selected_at: row.try_get("selected_at")?,
            selected_by: row.try_get("selected_by")?,
            source: row.try_get("selected_source")?,
        })))
    }
}

#[derive(Clone, Debug, serde::Serialize, sqlx::FromRow)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "DecisionDiscordPost"))]
struct DiscordPost {
    publication: String,
    thread_id: Option<String>,
    thread_url: Option<String>,
}

#[derive(Clone, Debug, serde::Serialize, sqlx::FromRow)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "DecisionOpinion"))]
pub struct Opinion {
    event_id: Uuid,
    source: String,
    created_at: DateTime<Utc>,
    text: Option<String>,
    delivery: Option<String>,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
struct DecisionOption {
    ordinal: i16,
    label: String,
    key: Option<String>,
    detail: String,
    recommendation_percent: Option<i16>,
    recommended: bool,
}

#[derive(Clone, Debug, serde::Serialize, sqlx::FromRow)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "DecisionEntry"))]
pub struct Entry {
    pub request_id: Uuid,
    #[serde(rename = "ref")]
    request_ref: String,
    title: String,
    context: String,
    agent_id: String,
    agent_name: String,
    project_name: Option<String>,
    item_title: Option<String>,
    #[serde(skip)]
    #[cfg_attr(feature = "dashboard-ts", ts(skip))]
    frozen_display: bool,
    record_only: bool,
    multiple: bool,
    pub created_at: DateTime<Utc>,
    pub lifecycle: Lifecycle,
    selectable: bool,
    not_selectable_reason: Option<String>,
    #[sqlx(json)]
    options: Vec<DecisionOption>,
    #[sqlx(flatten)]
    #[cfg_attr(feature = "dashboard-ts", ts(as = "Option<Selection>"))]
    pub selection: Chosen,
    delivery: Option<String>,
    delivery_detail: Option<String>,
    opinion_count: i64,
    #[sqlx(json)]
    images: Vec<Image>,
    conclusion: Option<String>,
    closed_at: Option<DateTime<Utc>>,
    #[sqlx(flatten)]
    discord: DiscordPost,
    #[sqlx(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    opinions: Option<Vec<Opinion>>,
}

impl Entry {
    pub fn resolve_agent_name(&mut self, config: Option<&crate::config::Config>) {
        if !self.frozen_display {
            self.agent_name = agent_name(config, &self.agent_id);
        }
    }
}

const ENTRIES: &str = concat!(
    "SELECT q.*, q.not_selectable_reason IS NULL AS selectable FROM (
         SELECT r.request_id, r.request_ref, r.title, r.context, r.requester_agent_id AS agent_id,
                r.record_only, r.multiple, r.created_at, r.images, r.conclusion, r.closed_at,
                COALESCE(display_pub.display->>'agent_name',r.requester_agent_id) AS agent_name,
                display_pub.display IS NOT NULL AS frozen_display,
                CASE WHEN display_pub.display IS NULL THEN NULLIF(btrim(display_project.name),'')
                     WHEN display_project.id=display_pub.display->>'project_id' THEN display_pub.display->>'project_name' END AS project_name,
                CASE WHEN display_pub.display IS NULL AND display_project.id IS NOT NULL THEN NULLIF(btrim(display_item.title),'')
                     WHEN display_project.id=display_pub.display->>'project_id' THEN display_pub.display->>'item_title' END AS item_title, ",
    lifecycle!(),
    ",
                CASE WHEN s.event_id IS NOT NULL THEN 'already_selected'
                     WHEN r.closed_at IS NOT NULL OR r.expires_at <= clock_timestamp() THEN 'closed'
                     WHEN p.state IS DISTINCT FROM 'disabled' THEN 'not_published'
                     WHEN EXISTS (SELECT 1 FROM remote_agent_requests w
                                  WHERE w.work_decision = r.request_id) THEN 'forum_only'
                     END AS not_selectable_reason,
                (SELECT COALESCE(jsonb_agg(jsonb_build_object(
                            'ordinal', o.ordinal, 'label', o.label, 'key', o.option_key,
                            'detail', o.detail, 'recommendation_percent', o.recommendation_percent,
                            'recommended', o.recommended)
                            ORDER BY o.ordinal), '[]')
                 FROM decision_options o WHERE o.request_id = r.request_id) AS options,
                CASE WHEN NOT r.multiple THEN s.option_ordinals[1] END AS selected_ordinal,
                s.option_ordinals AS selected_ordinals, s.created_at AS selected_at,
                s.actor_user_id AS selected_by, s.source AS selected_source,
                (SELECT string_agg(o.label, ', ' ORDER BY o.ordinal) FROM decision_options o
                 WHERE o.request_id = r.request_id AND o.ordinal = ANY(s.option_ordinals))
                    AS selected_label,
                a.state AS delivery, a.detail AS delivery_detail,
                (SELECT COUNT(*) FROM decision_input_events o
                 WHERE o.request_id = r.request_id AND o.kind = 'opinion') AS opinion_count,
                CASE COALESCE(p.state, 'pending') WHEN 'disabled' THEN 'published'
                     ELSE COALESCE(p.state, 'pending') END AS publication,
                p.forum_thread_id AS thread_id,
                CASE WHEN r.scope = 'dm' THEN 'https://discord.com/channels/@me/' || d.dm_channel_id || '/' || d.dm_message_id
                     ELSE 'https://discord.com/channels/' || f.guild_id || '/' || p.forum_thread_id END AS thread_url
         FROM decision_requests r
         JOIN decision_publication_status p USING (request_id)
         LEFT JOIN decision_forums f ON f.forum_id = p.forum_id
         LEFT JOIN decision_publications d ON d.request_id = r.request_id AND d.place = 'dm' AND d.deleted_at IS NULL
         LEFT JOIN decision_publications display_pub ON display_pub.request_id=r.request_id AND display_pub.place=p.preferred
         LEFT JOIN decision_input_events s
                ON s.request_id = r.request_id AND s.kind = 'selection'
         LEFT JOIN decision_delivery_attempts a ON a.event_id = s.event_id ", related_joins!(), "
         WHERE (r.scope <> 'dm' OR r.recipient_user_id=$6)
     ) q
     WHERE ($1::UUID IS NULL OR q.request_id = $1)
       AND ($2::TEXT IS NULL OR q.lifecycle = $2)
       AND ($3::TIMESTAMPTZ IS NULL OR (q.created_at, q.request_id) < ($3, $4))
     ORDER BY q.created_at DESC, q.request_id DESC LIMIT $5"
);

pub const SNAPSHOT: &str = "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY";

pub async fn page(
    pool: &PgPool,
    lifecycle: Option<&str>,
    before: Option<(DateTime<Utc>, Uuid)>,
    limit: i64,
    viewer: Option<&str>,
) -> Result<(i64, Vec<Entry>), sqlx::Error> {
    let mut tx = pool.begin_with(SNAPSHOT).await?;
    let open_count = sqlx::query_scalar(
        "SELECT COUNT(*) FROM decision_requests r
         WHERE r.closed_at IS NULL AND (r.scope <> 'dm' OR r.recipient_user_id=$1)
           AND NOT EXISTS (SELECT 1 FROM decision_input_events s
                           WHERE s.request_id = r.request_id AND s.kind = 'selection')",
    )
    .bind(viewer)
    .fetch_one(&mut *tx)
    .await?;
    let entries = sqlx::query_as(ENTRIES)
        .bind(None::<Uuid>)
        .bind(lifecycle)
        .bind(before.map(|(at, _)| at))
        .bind(before.map(|(_, id)| id))
        .bind(limit)
        .bind(viewer)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((open_count, entries))
}

pub async fn entry<'e>(
    pool: impl sqlx::PgExecutor<'e>,
    id: Uuid,
    viewer: Option<&str>,
) -> Result<Option<Entry>, sqlx::Error> {
    sqlx::query_as(ENTRIES)
        .bind(id)
        .bind(None::<&str>)
        .bind(None::<DateTime<Utc>>)
        .bind(None::<Uuid>)
        .bind(1_i64)
        .bind(viewer)
        .fetch_optional(pool)
        .await
}

pub async fn detail(
    pool: &PgPool,
    id: Uuid,
    viewer: Option<&str>,
) -> Result<Option<Entry>, sqlx::Error> {
    let mut tx = pool.begin_with(SNAPSHOT).await?;
    let Some(mut entry) = entry(&mut *tx, id, viewer).await? else {
        return Ok(None);
    };
    let opinions = sqlx::query_as(
        "SELECT e.event_id, e.source, e.created_at, a.state AS delivery,
                CASE WHEN r.record_only THEN e.pending_text END AS text
         FROM decision_input_events e JOIN decision_requests r USING (request_id)
         LEFT JOIN decision_delivery_attempts a USING (event_id)
         WHERE e.request_id = $1 AND e.kind = 'opinion' ORDER BY e.admission_sequence",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    entry.opinions = Some(opinions);
    Ok(Some(entry))
}
