use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Number, Value};
use sqlx::{FromRow, PgPool, Postgres, QueryBuilder, Row};

use crate::db::session_agent_resolution::parse_channel_name_from_session_key;
use crate::utils::api::clamp_api_limit;

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Default, Serialize, sqlx::FromRow)]
pub struct TranscriptView {
    pub id: i64,
    pub turn_id: String,
    pub session_key: Option<String>,
    pub channel_id: Option<String>,
    pub agent_id: Option<String>,
    pub provider: Option<String>,
    pub dispatch_id: Option<String>,
    #[sqlx(skip)]
    pub kanban_card_id: Option<String>,
    #[sqlx(skip)]
    pub dispatch_title: Option<String>,
    #[sqlx(skip)]
    pub card_title: Option<String>,
    #[sqlx(skip)]
    pub github_issue_number: Option<i64>,
    pub user_message: String,
    pub assistant_message: String,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<i64>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<i64>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_create_tokens: Option<i64>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<i64>,
    #[sqlx(skip)]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[sqlx(skip)]
    #[cfg_attr(feature = "dashboard-ts", ts(optional, type = "number"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<Number>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_turn_id: Option<String>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_turn_ids: Option<Vec<String>>,
    #[cfg_attr(feature = "dashboard-ts", ts(as = "Vec<serde_json::Value>"))]
    pub events: Value,
    #[sqlx(skip)]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_summary: Option<TranscriptEventSummary>,
    pub duration_ms: Option<i64>,
    pub created_at: String,
}

fn agreed<T: PartialEq>(mut values: impl Iterator<Item = T>) -> Option<T> {
    let first = values.next()?;
    values.all(|value| value == first).then_some(first)
}

fn valid_model(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./:[]".contains(&b))
}

fn valid_cost(cost: &Number) -> bool {
    cost.as_f64().is_some_and(|v| v >= 0.0)
}

impl TranscriptView {
    fn project_events(&mut self) {
        let Some(events) = self.events.as_array_mut() else {
            self.events = Value::Array(Vec::new());
            return;
        };
        events.retain(Value::is_object);
        let roots = events.iter().filter(|e| e["parent_span_id"].is_null());
        self.model = agreed(
            roots
                .clone()
                .filter(|e| {
                    matches!(
                        e["kind"].as_str(),
                        Some("assistant" | "tool_use" | "result" | "error")
                    )
                })
                .filter_map(|e| e["model"].as_str())
                .filter(|id| valid_model(id)),
        )
        .map(str::to_owned);
        self.cost_usd = agreed(
            roots
                .filter(|e| matches!(e["kind"].as_str(), Some("result" | "error")))
                .filter_map(|e| e["cost_usd"].as_number())
                .filter(|n| valid_cost(n)),
        )
        .cloned();
        for fields in events.iter_mut().filter_map(Value::as_object_mut) {
            fields.remove("model");
            fields.remove("cost_usd");
            for key in ["exec_ms", "tokens", "queued_ms", "waiting_ms"] {
                if fields.get(key).is_some_and(|v| !v.is_u64()) {
                    fields.remove(key);
                }
            }
        }
    }
}

#[derive(Debug, Serialize)]
pub struct LiveTranscriptView {
    #[serde(flatten)]
    pub turn: TranscriptView,
    pub status: &'static str,
    pub revision: u64,
    pub partial: bool,
}

impl LiveTranscriptView {
    pub fn new(mut turn: TranscriptView, revision: u64, known_events: Option<usize>) -> Self {
        turn.project_events();
        if let (Some(known), Some(events)) = (known_events, turn.events.as_array_mut()) {
            events.drain(..known.min(events.len()));
        }
        Self {
            turn,
            status: "running",
            revision,
            partial: known_events.is_some(),
        }
    }
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Serialize, FromRow)]
pub struct TranscriptEventSummary {
    #[sqlx(try_from = "i64")]
    pub tools: u64,
    #[sqlx(try_from = "i64")]
    pub errors: u64,
    #[sqlx(try_from = "i64")]
    pub thinking: u64,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct TranscriptChannelSummary {
    pub channel_id: String,
    pub name: Option<String>,
    pub parent_channel_id: Option<String>,
    pub last_at: String,
}

pub struct TranscriptCursor {
    created_at: Option<DateTime<Utc>>,
    id: i64,
}

const POSTGRES_MIN_UNIX_MICROS: i64 = -210_866_803_200_000_000;

impl TranscriptCursor {
    fn encode(&self) -> String {
        let micros = self.created_at.map(|t| t.timestamp_micros());
        URL_SAFE_NO_PAD.encode(serde_json::json!([micros, self.id]).to_string())
    }

    pub fn decode(encoded: &str) -> Option<Self> {
        if encoded.len() > 64 {
            return None;
        }
        let bytes = URL_SAFE_NO_PAD.decode(encoded).ok()?;
        let (micros, id): (Option<i64>, i64) = serde_json::from_slice(&bytes).ok()?;
        let created_at = match micros {
            Some(us) if us >= POSTGRES_MIN_UNIX_MICROS => {
                Some(DateTime::from_timestamp_micros(us)?)
            }
            Some(_) => return None,
            None => None,
        };
        let key = Self { created_at, id };
        (key.encode() == encoded).then_some(key)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TranscriptEventsMode {
    Full,
    Summary,
}

pub struct TranscriptListOptions<'a> {
    pub limit: usize,
    pub channel_id: Option<&'a str>,
    pub q: Option<&'a str>,
    pub before: Option<TranscriptCursor>,
    pub events: TranscriptEventsMode,
}

pub struct TranscriptPage {
    pub transcripts: Vec<TranscriptView>,
    pub next_before: Option<String>,
}

fn owned_query(
    agent_id: &str,
    filter: impl FnOnce(&mut QueryBuilder<Postgres>),
) -> QueryBuilder<Postgres> {
    let mut query = QueryBuilder::new("WITH requester(id) AS NOT MATERIALIZED (SELECT ");
    query.push_bind(agent_id).push(
        "::text), eligible AS NOT MATERIALIZED (SELECT st.* FROM session_transcripts st WHERE TRUE",
    );
    filter(&mut query);
    query.push(
        r#"), owned AS NOT MATERIALIZED (
        SELECT st.* FROM eligible st, requester r WHERE st.agent_id = r.id AND NULLIF(BTRIM(r.id), '') = r.id
        UNION ALL
        SELECT st.* FROM eligible st, requester r
         WHERE st.agent_id <> r.id AND NULLIF(BTRIM(st.agent_id), '') = r.id
        UNION ALL
        SELECT st.* FROM eligible st JOIN sessions s ON s.session_key = st.session_key, requester r
         WHERE NULLIF(BTRIM(st.agent_id), '') IS NULL AND NULLIF(BTRIM(s.agent_id), '') = r.id
        UNION ALL
        SELECT st.* FROM eligible st JOIN task_dispatches d ON d.id = st.dispatch_id
          LEFT JOIN sessions s ON s.session_key = st.session_key, requester r
         WHERE NULLIF(BTRIM(st.agent_id), '') IS NULL AND NULLIF(BTRIM(s.agent_id), '') IS NULL
           AND d.to_agent_id = r.id
    )"#,
    );
    query
}

const SUMMARY_JOIN: &str = r#" LEFT JOIN LATERAL (
    SELECT COUNT(*) FILTER (WHERE e->>'kind' = 'tool_use') AS tools,
           COUNT(*) FILTER (WHERE e->>'kind' = 'error' OR e->'is_error' = 'true'::jsonb) AS errors,
           COUNT(*) FILTER (WHERE e->>'kind' = 'thinking') AS thinking,
           ARRAY_AGG(DISTINCT (e->>'model') COLLATE "C") FILTER (
               WHERE e->>'parent_span_id' IS NULL AND e->>'kind' IN ('assistant','tool_use','result','error')
                 AND jsonb_typeof(e->'model') = 'string' AND octet_length(e->>'model') <= 128) AS models,
           ARRAY_AGG(DISTINCT e->>'cost_usd') FILTER (
               WHERE e->>'parent_span_id' IS NULL AND e->>'kind' IN ('result','error')
                 AND jsonb_typeof(e->'cost_usd') = 'number') AS costs
      FROM jsonb_array_elements(CASE WHEN jsonb_typeof(st.events_json) = 'array'
                                     THEN st.events_json ELSE '[]'::jsonb END) AS e
     WHERE jsonb_typeof(e) = 'object'
) ev ON TRUE"#;

async fn transcript_page(
    pool: &PgPool,
    agent_id: &str,
    options: TranscriptListOptions<'_>,
    turn_id: Option<&str>,
) -> Result<TranscriptPage, sqlx::Error> {
    let mut query = owned_query(agent_id, |q| {
        if let Some(turn) = turn_id {
            q.push(" AND st.turn_id = ").push_bind(turn);
        }
        if let Some(channel) = options.channel_id {
            q.push(" AND st.channel_id = ").push_bind(channel);
        }
        if let Some(term) = options.q.map(str::trim).filter(|term| !term.is_empty()) {
            q.push(" AND POSITION(LOWER(")
                .push_bind(term)
                .push(") IN LOWER(COALESCE(st.user_message, '') || ' ' || COALESCE(st.assistant_message, ''))) > 0");
        }
        if let Some(key) = &options.before {
            if let Some(ts) = key.created_at {
                q.push(" AND (st.created_at, st.id) < (")
                    .push_bind(ts)
                    .push(",")
                    .push_bind(key.id)
                    .push(")");
            } else {
                q.push(" AND (st.created_at IS NOT NULL OR st.id < ")
                    .push_bind(key.id)
                    .push(")");
            }
        }
    });
    let limit = clamp_api_limit(Some(options.limit)) as i64;
    let summary = options.events == TranscriptEventsMode::Summary;
    query.push(", candidates AS MATERIALIZED (SELECT id, turn_id, created_at FROM owned ORDER BY created_at DESC, id DESC LIMIT ")
        .push_bind(limit + 1).push("), page AS MATERIALIZED (SELECT *, COUNT(*) OVER () > ")
        .push_bind(limit).push(" AS has_more FROM candidates ORDER BY created_at DESC, id DESC LIMIT ").push_bind(limit);
    query.push(r#"), targets AS NOT MATERIALIZED (
               SELECT entity_id, action, NULLIF(BTRIM(detail->>'parent_turn_id'), '') AS parent_id
                 FROM audit_logs
                WHERE entity_type = 'delegation_target' AND actor = 'agent-handoff'
                  AND jsonb_typeof(detail->'parent_turn_id') = 'string'
           ), parents AS (
               SELECT p.id, MIN(a.parent_id) AS parent_turn_id
                 FROM page p
                 JOIN turns t ON t.turn_id = p.turn_id AND (t.agent_id IS NULL OR t.agent_id = $1)
                 CROSS JOIN LATERAL unnest(t.consumed_origin_ids) AS o(origin)
                 JOIN targets a ON a.entity_id = o.origin AND a.action = 'channel=' || COALESCE(t.thread_id, t.channel_id)
                WHERE a.parent_id <> p.turn_id
                GROUP BY p.id HAVING COUNT(DISTINCT a.parent_id) = 1
           ), children AS (
               SELECT p.id, ARRAY_AGG(DISTINCT ct.turn_id ORDER BY ct.turn_id) AS child_turn_ids
                 FROM page p
                 JOIN targets a ON a.parent_id = p.turn_id
                 JOIN turns ct ON ct.consumed_origin_ids @> ARRAY[a.entity_id]::TEXT[]
                              AND a.action = 'channel=' || COALESCE(ct.thread_id, ct.channel_id)
                WHERE ct.turn_id <> p.turn_id
                GROUP BY p.id
           )
           SELECT st.id, st.turn_id, st.session_key, st.channel_id, st.agent_id, st.provider,
                  st.dispatch_id, st.user_message, st.assistant_message,
                  CASE WHEN t.input_tokens > 0 THEN t.input_tokens END AS input_tokens,
                  CASE WHEN t.output_tokens > 0 THEN t.output_tokens END AS output_tokens,
                  CASE WHEN t.cache_create_tokens > 0 THEN t.cache_create_tokens END AS cache_create_tokens,
                  CASE WHEN t.cache_read_tokens > 0 THEN t.cache_read_tokens END AS cache_read_tokens,
                  parents.parent_turn_id, children.child_turn_ids, "#);
    query.push(if summary {
        "'[]'::jsonb AS events, ev.*,"
    } else {
        "st.events_json AS events,"
    });
    query.push(r#" p.has_more, p.created_at AS cursor_at, COALESCE(ta.duration_ms, t.duration_ms, st.duration_ms)::BIGINT AS duration_ms,
                  COALESCE(to_char(st.created_at, 'YYYY-MM-DD HH24:MI:SS'), '') AS created_at
             FROM page p JOIN session_transcripts st ON st.id = p.id
             LEFT JOIN parents ON parents.id = p.id
             LEFT JOIN children ON children.id = p.id
             LEFT JOIN turns t ON t.turn_id = st.turn_id AND (t.agent_id IS NULL OR t.agent_id = $1)
             LEFT JOIN turns_archive ta ON ta.turn_id = st.turn_id AND (ta.agent_id IS NULL OR ta.agent_id = $1)"#);
    if summary {
        query.push(SUMMARY_JOIN);
    }
    query.push(" ORDER BY p.created_at DESC, p.id DESC");
    let rows = query.build().fetch_all(pool).await?;
    let next_before = if let Some(last) = rows.last()
        && last.try_get::<bool, _>("has_more")?
    {
        Some(
            TranscriptCursor {
                created_at: last.try_get("cursor_at")?,
                id: last.try_get("id")?,
            }
            .encode(),
        )
    } else {
        None
    };
    let transcripts = rows
        .iter()
        .map(|row| {
            let mut view = TranscriptView::from_row(row)?;
            if summary {
                view.event_summary = Some(TranscriptEventSummary::from_row(row)?);
                let models: Option<Vec<String>> = row.try_get("models")?;
                view.model = agreed(models.into_iter().flatten().filter(|id| valid_model(id)));
                let costs: Option<Vec<String>> = row.try_get("costs")?;
                view.cost_usd = agreed(
                    costs
                        .into_iter()
                        .flatten()
                        .filter_map(|v| serde_json::from_str(&v).ok())
                        .filter(valid_cost),
                );
            } else {
                view.project_events();
            }
            Ok(view)
        })
        .collect::<Result<_, sqlx::Error>>()?;
    Ok(TranscriptPage {
        transcripts,
        next_before,
    })
}

pub async fn list_transcripts_page_pg(
    pool: &PgPool,
    agent_id: &str,
    options: TranscriptListOptions<'_>,
) -> Result<TranscriptPage, sqlx::Error> {
    transcript_page(pool, agent_id, options, None).await
}

impl<'a> TranscriptListOptions<'a> {
    fn full(limit: usize, q: Option<&'a str>) -> Self {
        Self {
            limit,
            before: None,
            channel_id: None,
            q,
            events: TranscriptEventsMode::Full,
        }
    }
}

pub async fn list_transcripts_pg(
    pool: &PgPool,
    agent_id: &str,
    limit: usize,
    q: Option<&str>,
) -> Result<Vec<TranscriptView>, sqlx::Error> {
    Ok(
        list_transcripts_page_pg(pool, agent_id, TranscriptListOptions::full(limit, q))
            .await?
            .transcripts,
    )
}

pub async fn get_transcript_pg(
    pool: &PgPool,
    agent_id: &str,
    turn_id: &str,
) -> Result<Option<TranscriptView>, sqlx::Error> {
    Ok(transcript_page(
        pool,
        agent_id,
        TranscriptListOptions::full(1, None),
        Some(turn_id),
    )
    .await?
    .transcripts
    .pop())
}

pub async fn list_transcript_channels_pg(
    pool: &PgPool,
    agent_id: &str,
) -> Result<Vec<TranscriptChannelSummary>, sqlx::Error> {
    let mut query = owned_query(agent_id, |q| {
        q.push(" AND st.created_at >= NOW() - INTERVAL '90 days' AND NULLIF(BTRIM(st.channel_id), '') IS NOT NULL");
    });
    query.push(r#", channels AS MATERIALIZED (
        SELECT channel_id, MAX(created_at) AS last_at FROM owned GROUP BY channel_id
         ORDER BY last_at DESC, channel_id DESC LIMIT 50
    )
    SELECT ch.channel_id, ch.last_at,
           (ARRAY_AGG(t.thread_title ORDER BY o.created_at DESC, o.id DESC)
             FILTER (WHERE NULLIF(BTRIM(t.thread_title), '') IS NOT NULL))[1] AS name,
           (ARRAY_AGG(t.channel_id ORDER BY o.created_at DESC, o.id DESC)
             FILTER (WHERE NULLIF(BTRIM(t.channel_id), '') IS NOT NULL AND t.channel_id <> ch.channel_id))[1] AS parent_channel_id,
           (ARRAY_AGG(s.session_key ORDER BY o.created_at DESC, o.id DESC)
             FILTER (WHERE s.session_key IS NOT NULL))[1] AS session_key
      FROM channels ch JOIN owned o USING(channel_id)
      LEFT JOIN turns t ON t.turn_id = o.turn_id AND t.thread_id = ch.channel_id
                       AND (t.agent_id IS NULL OR t.agent_id = $1)
      LEFT JOIN sessions s ON s.session_key = o.session_key
                          AND (NULLIF(BTRIM(s.agent_id), '') IS NULL OR BTRIM(s.agent_id) = $1)
     GROUP BY ch.channel_id, ch.last_at ORDER BY ch.last_at DESC, ch.channel_id DESC"#);
    query
        .build()
        .fetch_all(pool)
        .await?
        .iter()
        .map(|row| {
            let name: Option<String> = row.try_get("name")?;
            let session: Option<String> = row.try_get("session_key")?;
            Ok(TranscriptChannelSummary {
                channel_id: row.try_get("channel_id")?,
                name: name.or_else(|| {
                    session
                        .as_deref()
                        .and_then(parse_channel_name_from_session_key)
                }),
                parent_channel_id: row.try_get("parent_channel_id")?,
                last_at: row
                    .try_get::<DateTime<Utc>, _>("last_at")?
                    .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
            })
        })
        .collect()
}
