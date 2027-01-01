use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Number, Value};
use sqlx::{FromRow, PgPool, Postgres, QueryBuilder, Row, postgres::PgRow};
use std::time::Duration;
use tokio::time::Instant;

use crate::db::session_agent_resolution::parse_channel_name_from_session_key;
use crate::db::session_transcripts::TRANSCRIPT_RETENTION_DAYS;
use crate::db::turns::{delivery_origin, human_origin, routine_of_input_origin};
use crate::domain::human_input::is_discord_key;
use crate::utils::api::clamp_api_limit;

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOrigin {
    Human,
    Routine,
    Agent,
    Decision,
}

impl TurnOrigin {
    fn of_input(origin: &str) -> Option<Self> {
        use crate::db::decisions::{discussion::request_of_result, event_of_origin};
        let delegated = |rest: &str| {
            let channel = rest.split_once(':').map_or("", |(channel, _)| channel);
            channel == "ref" || (!channel.is_empty() && channel.bytes().all(|b| b.is_ascii_digit()))
        };
        if routine_of_input_origin(origin).is_some() {
            Some(Self::Routine)
        } else if event_of_origin(origin).is_some() || request_of_result(origin).is_some() {
            Some(Self::Decision)
        } else if origin.strip_prefix("dlg:").is_some_and(delegated)
            || origin.starts_with("dlg-wake:")
        {
            Some(Self::Agent)
        } else {
            None
        }
    }

    fn of_turn(turn_id: &str, origins: &[String], routine_ran: bool) -> Option<Self> {
        if origins.contains(&human_origin(turn_id)) {
            Some(Self::Human)
        } else if routine_ran {
            Some(Self::Routine)
        } else if origins.contains(&delivery_origin(turn_id)) {
            None
        } else {
            agreed(origins.iter().filter_map(|origin| Self::of_input(origin)))
        }
    }
}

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
    #[sqlx(skip)]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<TurnOrigin>,
    #[sqlx(skip)]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub routine_name: Option<String>,
    #[cfg_attr(feature = "dashboard-ts", ts(skip))]
    #[serde(skip)]
    pub input_origin_ids: Vec<String>,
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
    fn set_origin(&mut self, row: &PgRow) -> Result<(), sqlx::Error> {
        let ran: Option<String> = row.try_get("ran_routine_id")?;
        self.origin = (self.origin)
            .or_else(|| TurnOrigin::of_turn(&self.turn_id, &self.input_origin_ids, ran.is_some()));
        if self.origin == Some(TurnOrigin::Routine) {
            let names: Option<Value> = row.try_get("routine_names")?;
            let mut named =
                (self.input_origin_ids.iter()).filter_map(|origin| routine_of_input_origin(origin));
            self.routine_name = (ran.as_deref().or_else(|| named.next()))
                .and_then(|id| names.as_ref()?[id].as_str())
                .map(str::to_owned);
        }
        Ok(())
    }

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
    pub fn next_revision() -> u64 {
        use std::sync::{
            LazyLock,
            atomic::{AtomicU64, Ordering},
        };
        static NEXT: LazyLock<AtomicU64> =
            LazyLock::new(|| AtomicU64::new(Utc::now().timestamp_micros().unsigned_abs()));
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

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

fn search_term(raw: &str) -> Option<String> {
    let term = raw.replace('\0', "");
    let term = term.trim();
    (!term.is_empty()).then(|| term.to_owned())
}

fn push_matching(query: &mut QueryBuilder<Postgres>, term: &str, by_letter_pairs: bool) {
    const SPOKEN: &str = "st.user_message || ' ' || st.assistant_message";
    if by_letter_pairs && term.chars().nth(1).is_some() {
        query
            .push(format!(
                " AND transcript_letter_pairs({SPOKEN}) @> transcript_letter_pairs("
            ))
            .push_bind(term)
            .push(")");
    }
    query
        .push(" AND POSITION(LOWER(")
        .push_bind(term)
        .push(format!(") IN LOWER({SPOKEN})) > 0"));
}

fn push_before(query: &mut QueryBuilder<Postgres>, key: &TranscriptCursor) {
    if let Some(ts) = key.created_at {
        query
            .push(" AND (st.created_at, st.id) < (")
            .push_bind(ts)
            .push(",")
            .push_bind(key.id)
            .push(")");
    } else {
        query
            .push(" AND (st.created_at IS NOT NULL OR st.id < ")
            .push_bind(key.id)
            .push(")");
    }
}

fn owned_query(
    agent_id: Option<&str>,
    filter: impl FnOnce(&mut QueryBuilder<Postgres>),
) -> QueryBuilder<Postgres> {
    let owner_is = if agent_id.is_some() {
        "= r.id"
    } else {
        "IS NOT NULL"
    };
    let mut query = QueryBuilder::new("WITH requester(id) AS NOT MATERIALIZED (SELECT ");
    query.push_bind(agent_id).push(
        "::text), eligible AS NOT MATERIALIZED (SELECT st.* FROM transcript_records st WHERE TRUE",
    );
    filter(&mut query);
    query.push(format!(
        r#"), owned AS NOT MATERIALIZED (
        SELECT st.*, NULLIF(BTRIM(st.agent_id), '') AS owner_id FROM eligible st, requester r
         WHERE NULLIF(BTRIM(st.agent_id), '') {owner_is}
        UNION ALL
        SELECT st.*, NULLIF(BTRIM(s.agent_id), '') FROM eligible st
          JOIN sessions s ON s.session_key = st.session_key, requester r
         WHERE NULLIF(BTRIM(st.agent_id), '') IS NULL AND NULLIF(BTRIM(s.agent_id), '') {owner_is}
        UNION ALL
        SELECT st.*, d.to_agent_id FROM eligible st JOIN task_dispatches d ON d.id = st.dispatch_id
          LEFT JOIN sessions s ON s.session_key = st.session_key, requester r
         WHERE NULLIF(BTRIM(st.agent_id), '') IS NULL AND NULLIF(BTRIM(s.agent_id), '') IS NULL
           AND d.to_agent_id {owner_is}
    )"#
    ));
    query
}

fn routine_join(turn_id: &str, origins: &str) -> String {
    format!(
        " LEFT JOIN LATERAL (
             SELECT MIN(found.routine_id) FILTER (WHERE found.ran) AS ran_routine_id,
                    jsonb_object_agg(r.id, COALESCE(d.value::jsonb->>'name', r.name)) FILTER (WHERE r.status <> 'detached') AS routine_names
               FROM (SELECT routine_id, TRUE AS ran
                       FROM routine_runs WHERE turn_id = {turn_id}
                     UNION ALL
                     SELECT split_part(origin, ':', 2), FALSE
                       FROM unnest({origins}) AS o(origin)
                      WHERE origin LIKE 'routine:%') found
               LEFT JOIN routines r ON r.id = found.routine_id
               LEFT JOIN kv_meta d ON d.scope_key = r.id AND d.setting_name = 'routine-display'
         ) routine ON TRUE"
    )
}

pub async fn fill_live_origins(
    pool: &PgPool,
    turns: &mut [LiveTranscriptView],
) -> Result<(), sqlx::Error> {
    if turns.is_empty() {
        return Ok(());
    }
    let (ids, routines): (Vec<_>, Vec<_>) = turns
        .iter()
        .map(|LiveTranscriptView { turn, .. }| {
            let routine = |origin: &&String| routine_of_input_origin(origin).is_some();
            (
                turn.turn_id.clone(),
                turn.input_origin_ids.iter().find(routine).cloned(),
            )
        })
        .unzip();
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT ran_routine_id, routine_names
           FROM unnest($1::text[], $2::text[]) WITH ORDINALITY AS live(turn_id, origin, n){}
          ORDER BY live.n",
        routine_join("live.turn_id", "ARRAY[live.origin]")
    )))
    .bind(ids)
    .bind(routines)
    .fetch_all(pool)
    .await?;
    for (live, row) in turns.iter_mut().zip(&rows) {
        live.turn.set_origin(row)?;
    }
    Ok(())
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
    let mut query = owned_query(Some(agent_id), |q| {
        if let Some(turn) = turn_id {
            q.push(" AND st.turn_id = ").push_bind(turn);
        }
        if let Some(channel) = options.channel_id {
            q.push(" AND st.channel_id = ").push_bind(channel);
        }
        if let Some(term) = options.q.and_then(search_term) {
            push_matching(q, &term, true);
        }
        if let Some(key) = &options.before {
            push_before(q, key);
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
                  parents.parent_turn_id, children.child_turn_ids,
                  COALESCE(t.consumed_origin_ids || ta.consumed_origin_ids, '{}') AS input_origin_ids,
                  routine.ran_routine_id, routine.routine_names, "#);
    query.push(if summary {
        "'[]'::jsonb AS events, ev.*,"
    } else {
        "st.events_json AS events,"
    });
    query.push(r#" p.has_more, p.created_at AS cursor_at, st.duration_ms,
                  COALESCE(to_char(st.created_at, 'YYYY-MM-DD HH24:MI:SS'), '') AS created_at
             FROM page p
             CROSS JOIN LATERAL (
                 SELECT * FROM transcript_records WHERE id = p.id OFFSET 0
             ) st
             LEFT JOIN parents ON parents.id = p.id
             LEFT JOIN children ON children.id = p.id
             LEFT JOIN turns t ON t.turn_id = st.turn_id AND (t.agent_id IS NULL OR t.agent_id = $1)
             LEFT JOIN turns_archive ta ON ta.turn_id = st.turn_id AND (ta.agent_id IS NULL OR ta.agent_id = $1)"#);
    query.push(routine_join(
        "st.turn_id",
        "t.consumed_origin_ids || ta.consumed_origin_ids",
    ));
    if summary {
        query.push(SUMMARY_JOIN);
    }
    query.push(" ORDER BY p.created_at DESC, p.id DESC");
    let rows = query.build().persistent(false).fetch_all(pool).await?;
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
            view.set_origin(row)?;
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
    pub fn full(limit: usize, q: Option<&'a str>) -> Self {
        Self {
            limit,
            before: None,
            channel_id: None,
            q,
            events: TranscriptEventsMode::Full,
        }
    }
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
    let mut query = owned_query(Some(agent_id), |q| {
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

pub struct TranscriptSearch<'a> {
    pub q: &'a str,
    pub agent_id: Option<&'a str>,
    pub from: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub before: Option<TranscriptCursor>,
    pub limit: usize,
    pub deadline: Instant,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct TranscriptHit {
    pub agent_id: String,
    pub agent_name: String,
    pub channel_id: Option<String>,
    pub turn_id: String,
    pub created_at: String,
    pub sentence: String,
    pub match_start: i32,
    pub match_length: i32,
    pub open_before: String,
    pub discord_url: Option<String>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct TranscriptSearchPage {
    pub results: Vec<TranscriptHit>,
    pub next_before: Option<String>,
    pub searched_to: String,
}

const SEARCH_BUDGET: Duration = Duration::from_millis(900);
const FIRST_SEARCH_SPAN: chrono::Duration = chrono::Duration::hours(6);
const PLAIN_READ_SPAN: chrono::Duration = chrono::Duration::days(1);
const CLOCK_SKEW: chrono::Duration = chrono::Duration::minutes(5);
const SLOW_SPAN_DIVISOR: i32 = 8;
const SHORTEST_TRY: Duration = Duration::from_millis(20);
const SENTENCE_LETTERS: usize = 160;
const LETTERS_BEFORE_MATCH: usize = 40;

pub fn transcript_search_deadline() -> Instant {
    Instant::now() + SEARCH_BUDGET
}

pub async fn searchable_agents_pg(pool: &PgPool) -> Result<Vec<(String, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, COALESCE(NULLIF(BTRIM(name_ko), ''), name) FROM agents ORDER BY 2, id",
    )
    .fetch_all(pool)
    .await
}

fn rfc3339(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
}

fn discord_post_url(guild: Option<&str>, turn_id: &str) -> Option<String> {
    let (channel, post) = turn_id.strip_prefix("discord:")?.split_once(':')?;
    let ids = [guild?.trim(), channel, post].map(|id| id.parse::<u64>().ok().filter(|id| *id > 0));
    let [Some(guild), Some(channel), Some(post)] = ids else {
        return None;
    };
    if !is_discord_key(post) {
        return None;
    }
    Some(format!(
        "https://discord.com/channels/{guild}/{channel}/{post}"
    ))
}

async fn search_span(
    pool: &PgPool,
    search: &TranscriptSearch<'_>,
    term: &str,
    top: &TranscriptCursor,
    bottom: DateTime<Utc>,
    wanted: usize,
    deadline: Instant,
) -> Result<Vec<sqlx::postgres::PgRow>, sqlx::Error> {
    let mut tx = tokio::time::timeout_at(deadline, pool.begin())
        .await
        .map_err(|_| sqlx::Error::PoolTimedOut)??;
    let left = deadline
        .saturating_duration_since(Instant::now())
        .as_millis()
        .max(1);
    sqlx::query("SELECT set_config('statement_timeout', $1, true)")
        .bind(left.to_string())
        .execute(&mut *tx)
        .await?;
    let shown = term.chars().count().min(SENTENCE_LETTERS);
    let lead = LETTERS_BEFORE_MATCH.min(SENTENCE_LETTERS - shown) as i32;
    let mut query = owned_query(search.agent_id, |q| {
        let recent = top
            .created_at
            .is_some_and(|at| at - bottom <= PLAIN_READ_SPAN);
        push_matching(q, term, !recent);
        push_before(q, top);
        q.push(" AND st.created_at >= ").push_bind(bottom);
    });
    query
        .push(
            ", hits AS MATERIALIZED (
            SELECT o.id, o.created_at, o.turn_id, o.channel_id, a.id AS agent_id,
                   COALESCE(NULLIF(BTRIM(a.name_ko), ''), a.name) AS agent_name,
                   o.user_message || ' ' || o.assistant_message AS spoken
              FROM owned o JOIN agents a ON a.id = o.owner_id
             ORDER BY o.created_at DESC, o.id DESC LIMIT ",
        )
        .push_bind(wanted as i64)
        .push("), placed AS (SELECT *, POSITION(LOWER(")
        .push_bind(term)
        .push(
            ") IN LOWER(spoken)) AS place FROM hits)
            SELECT id, created_at, turn_id, channel_id, agent_id, agent_name,
                   SUBSTRING(spoken FROM sentence_from FOR ",
        )
        .push_bind(SENTENCE_LETTERS as i32)
        .push(
            ") AS sentence, place - sentence_from AS match_start
              FROM placed, LATERAL (SELECT GREATEST(place - ",
        )
        .push_bind(lead)
        .push(", 1) AS sentence_from) shown ORDER BY created_at DESC, id DESC");
    let rows = query.build().persistent(false).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(rows)
}

fn stopped_by_time(error: &sqlx::Error) -> bool {
    let code = error.as_database_error().and_then(|error| error.code());
    matches!(error, sqlx::Error::PoolTimedOut) || code.as_deref() == Some("57014")
}

pub async fn search_transcripts_pg(
    pool: &PgPool,
    mut search: TranscriptSearch<'_>,
    guild: Option<&str>,
) -> Result<TranscriptSearchPage, sqlx::Error> {
    let deadline = search.deadline;
    let now = Utc::now();
    let kept = now - chrono::Duration::days(TRANSCRIPT_RETENTION_DAYS.into());
    let floor = search.from.map_or(kept, |from| from.max(kept));
    let end = search.until.unwrap_or(now + CLOCK_SKEW);
    let newest = TranscriptCursor {
        created_at: Some(end),
        id: 0,
    };
    let mut top = search
        .before
        .take()
        .filter(|key| key.created_at.is_none_or(|at| at < end))
        .unwrap_or(newest);
    let limit = clamp_api_limit(Some(search.limit));
    let term = search_term(search.q).unwrap_or_default();
    let mut results = Vec::new();
    let mut span = FIRST_SEARCH_SPAN;
    let mut advanced = false;
    let more = loop {
        let unread = |at: &DateTime<Utc>| *at > floor || (*at == floor && top.id > 0);
        let Some(at) = top.created_at.filter(|at| !term.is_empty() && unread(at)) else {
            break false;
        };
        if results.len() == limit {
            break true;
        }
        let bottom = (at - span).max(floor);
        let wanted = limit + 1 - results.len();
        let left = deadline.saturating_duration_since(Instant::now());
        let stop = if advanced {
            deadline
        } else {
            deadline - left / 2
        };
        let rows = search_span(pool, &search, &term, &top, bottom, wanted, stop).await;
        let rows = match rows {
            Err(error) if stopped_by_time(&error) => {
                if advanced || left < SHORTEST_TRY {
                    break true;
                }
                span = span / SLOW_SPAN_DIVISOR;
                continue;
            }
            rows => rows?,
        };
        for row in rows {
            let key = TranscriptCursor {
                created_at: row.try_get("created_at")?,
                id: row.try_get("id")?,
            };
            if results.len() == limit {
                return Ok(TranscriptSearchPage {
                    results,
                    next_before: Some(top.encode()),
                    searched_to: rfc3339(top.created_at.unwrap_or(floor)),
                });
            }
            let turn_id: String = row.try_get("turn_id")?;
            results.push(TranscriptHit {
                agent_id: row.try_get("agent_id")?,
                agent_name: row.try_get("agent_name")?,
                channel_id: row.try_get("channel_id")?,
                created_at: rfc3339(key.created_at.unwrap_or(floor)),
                sentence: row.try_get("sentence")?,
                match_start: row.try_get("match_start")?,
                match_length: term.chars().count().min(SENTENCE_LETTERS) as i32,
                open_before: TranscriptCursor {
                    id: key.id.saturating_add(1),
                    ..key
                }
                .encode(),
                discord_url: discord_post_url(guild, &turn_id),
                turn_id,
            });
            top = key;
        }
        top = TranscriptCursor {
            created_at: Some(bottom),
            id: 0,
        };
        advanced = true;
        span = span * 2;
    };
    Ok(TranscriptSearchPage {
        results,
        next_before: more.then(|| top.encode()),
        searched_to: rfc3339(top.created_at.unwrap_or(floor).min(now).max(floor)),
    })
}
