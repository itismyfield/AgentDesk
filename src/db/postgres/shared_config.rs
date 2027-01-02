use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use sqlx::{
    PgConnection, PgExecutor, PgPool, Postgres, postgres::PgArguments, query::Query, types::Json,
};

type Statement<'a> = Query<'a, Postgres, PgArguments>;

async fn changed(db: impl PgExecutor<'_>, query: Statement<'_>) -> sqlx::Result<bool> {
    Ok(query.execute(db).await?.rows_affected() == 1)
}

pub async fn value(db: impl PgExecutor<'_>, key: &str) -> sqlx::Result<Option<String>> {
    let query = sqlx::query_scalar("SELECT value FROM kv_meta WHERE key=$1");
    query.bind(key).fetch_optional(db).await
}

pub(crate) async fn locked_value(db: &mut PgConnection, key: &str) -> sqlx::Result<Option<String>> {
    let query = sqlx::query_scalar("SELECT value FROM kv_meta WHERE key=$1 FOR UPDATE");
    query.bind(key).fetch_optional(db).await
}

pub async fn values<T>(pool: &PgPool, keys: &[&str]) -> sqlx::Result<Vec<(String, T)>>
where
    T: for<'r> sqlx::Decode<'r, Postgres> + sqlx::Type<Postgres> + Send + Unpin,
{
    let query = sqlx::query_as("SELECT key, value FROM kv_meta WHERE key = ANY($1)");
    query.bind(keys).fetch_all(pool).await
}

pub(crate) async fn merge_runtime(
    db: &mut PgConnection,
    cleared: &[String],
    updates: &Map<String, Value>,
) -> sqlx::Result<Option<Json<Map<String, Value>>>> {
    let query = sqlx::query_scalar(
        "SELECT ((CASE WHEN jsonb_typeof(value::jsonb) = 'object' THEN value::jsonb ELSE '{}'::jsonb END)
                    - $1::text[]) || $2::jsonb FROM kv_meta WHERE key = 'runtime-config' FOR UPDATE"
    );
    let merge = query.bind(cleared).bind(Json(updates));
    merge.fetch_optional(db).await
}

pub(crate) async fn named_values(pool: &PgPool, name: &str) -> sqlx::Result<Vec<(String, String)>> {
    let query = sqlx::query_as("SELECT scope_key, value FROM kv_meta WHERE setting_name=$1");
    query.bind(name).fetch_all(pool).await
}

pub const HANDOFF_DAYS: i32 = 7;

pub async fn insert_discord_handoff(pool: &PgPool, scope: &str, value: &str) -> sqlx::Result<bool> {
    sqlx::query("DELETE FROM kv_meta WHERE setting_name='discord_handoff' AND expires_at <= NOW()")
        .execute(pool)
        .await?;
    let query = sqlx::query(
        "INSERT INTO kv_meta(setting_name,scope_key,value,expires_at)
        VALUES ('discord_handoff',$1,$2,NOW()+make_interval(days => $3)) ON CONFLICT(key) DO NOTHING",
    );
    changed(pool, query.bind(scope).bind(value).bind(HANDOFF_DAYS)).await
}

#[derive(Clone, Copy)]
pub struct Setting<'a>(pub &'static str, pub &'a str);

impl Setting<'_> {
    pub async fn lock_preference(self, db: &mut PgConnection) -> sqlx::Result<Option<String>> {
        let lock = sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended($1::text || ':' || $2::text, 0))",
        );
        lock.bind(self.0).bind(self.1).execute(&mut *db).await?;
        let read = sqlx::query_scalar(
            "SELECT value FROM kv_meta WHERE setting_name=$1 AND scope_key=$2 FOR UPDATE",
        );
        read.bind(self.0).bind(self.1).fetch_optional(db).await
    }

    pub async fn read(self, db: impl PgExecutor<'_>) -> sqlx::Result<Option<String>> {
        let query =
            sqlx::query_scalar("SELECT value FROM kv_meta WHERE setting_name=$2 AND scope_key=$1");
        query.bind(self.1).bind(self.0).fetch_optional(db).await
    }

    pub async fn put(
        self,
        db: impl PgExecutor<'_>,
        value: &str,
        permanent: bool,
    ) -> sqlx::Result<()> {
        let query = sqlx::query(
            "INSERT INTO kv_meta(setting_name,scope_key,value) VALUES ($1,$2,$3)
            ON CONFLICT(key) DO UPDATE SET value=EXCLUDED.value,
                expires_at=CASE WHEN NOT $4 THEN kv_meta.expires_at END",
        );
        let write = query.bind(self.0).bind(self.1).bind(value).bind(permanent);
        write.execute(db).await.map(drop)
    }

    pub async fn insert_if_absent(self, pool: &PgPool, value: &str) -> sqlx::Result<bool> {
        let query = sqlx::query(
            "INSERT INTO kv_meta(setting_name,scope_key,value) VALUES ($1,$2,$3) ON CONFLICT(key) DO NOTHING",
        );
        changed(pool, query.bind(self.0).bind(self.1).bind(value)).await
    }

    pub async fn exchange(
        self,
        db: impl PgExecutor<'_>,
        expected: &str,
        value: &str,
    ) -> sqlx::Result<bool> {
        let query = sqlx::query(
            "UPDATE kv_meta SET value=$4 WHERE setting_name=$1 AND scope_key=$2 AND value=$3",
        );
        let update = query.bind(self.0).bind(self.1).bind(expected).bind(value);
        changed(db, update).await
    }

    pub async fn put_or_merge(
        self,
        db: impl PgExecutor<'_>,
        initial: Option<&str>,
        fields: Value,
    ) -> sqlx::Result<()> {
        let query = sqlx::query(
            "INSERT INTO kv_meta(setting_name,scope_key,value) VALUES ($1,$2,COALESCE($3,$4::jsonb::text))
             ON CONFLICT(key) DO UPDATE SET value=(kv_meta.value::jsonb || $4::jsonb)::text",
        );
        let merge = query.bind(self.0).bind(self.1).bind(initial).bind(fields);
        merge.execute(db).await.map(drop)
    }

    pub async fn merge(self, pool: impl PgExecutor<'_>, fields: Value) -> sqlx::Result<bool> {
        let query = sqlx::query(
            "UPDATE kv_meta SET value=(value::jsonb || $3::jsonb)::text WHERE setting_name=$1 AND scope_key=$2",
        );
        changed(pool, query.bind(self.0).bind(self.1).bind(fields)).await
    }

    pub async fn delete_value(self, pool: &PgPool, value: &str) -> sqlx::Result<bool> {
        let query =
            sqlx::query("DELETE FROM kv_meta WHERE setting_name=$1 AND scope_key=$2 AND value=$3");
        changed(pool, query.bind(self.0).bind(self.1).bind(value)).await
    }
}

pub const CHANNEL_CONTROL: &str = "channel_control_v1";
pub const TERMINAL_MOVE: &str = "channel_pref:terminal_move";

pub async fn post_control(pool: &PgPool, key: &str, body: &str) -> sqlx::Result<bool> {
    sqlx::query("DELETE FROM kv_meta WHERE setting_name=$1 AND expires_at <= now()")
        .bind(CHANNEL_CONTROL)
        .execute(pool)
        .await?;
    let insert = sqlx::query(
        "INSERT INTO kv_meta(setting_name,scope_key,value,expires_at)
         VALUES($1,$2,$3,clock_timestamp()+interval '24 hours') ON CONFLICT(key) DO NOTHING
         RETURNING pg_notify('adk_channel_control','')",
    );
    changed(pool, insert.bind(CHANNEL_CONTROL).bind(key).bind(body)).await
}

pub async fn control_fresh(pool: &PgPool, key: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT expires_at > clock_timestamp()+interval '24 hours -10 seconds'
        FROM kv_meta WHERE setting_name=$1 AND scope_key=$2",
    )
    .bind(CHANNEL_CONTROL)
    .bind(key)
    .fetch_one(pool)
    .await
}

pub async fn pending_controls(
    pool: &PgPool,
    target: &str,
    bot: &str,
    provider: &str,
) -> sqlx::Result<Vec<(String, String)>> {
    sqlx::query_as("WITH pending AS MATERIALIZED (SELECT scope_key,value FROM kv_meta WHERE setting_name=$1
        AND expires_at > clock_timestamp()+interval '24 hours -10 seconds')
        SELECT scope_key,value FROM pending WHERE value::jsonb#>>'{request,target}'=$2 AND value::jsonb#>>'{request,bot}'=$3
        AND value::jsonb#>>'{request,body,provider}'=$4 AND value::jsonb->>'phase'='Pending'")
        .bind(CHANNEL_CONTROL).bind(target).bind(bot).bind(provider).fetch_all(pool).await
}

pub async fn choices(pool: &PgPool) -> sqlx::Result<Vec<String>> {
    let query = sqlx::query_scalar("SELECT value FROM kv_meta WHERE setting_name='session_choice'");
    query.fetch_all(pool).await
}

pub async fn insert_choice(pool: &PgPool, nonce: &str, raw: &str) -> sqlx::Result<()> {
    Setting("session_choice", nonce)
        .insert_if_absent(pool, raw)
        .await
        .map(drop)
}

pub async fn change_choice(
    pool: &PgPool,
    nonce: &str,
    expected: &str,
    next: Option<&str>,
) -> sqlx::Result<bool> {
    if let Some(raw) = next {
        let update = sqlx::query(
            "UPDATE kv_meta SET value=$3
            WHERE setting_name='session_choice' AND scope_key=$1 AND value=$2
            RETURNING pg_notify('adk_session_choice','')",
        );
        changed(pool, update.bind(nonce).bind(expected).bind(raw)).await
    } else {
        Setting("session_choice", nonce)
            .delete_value(pool, expected)
            .await
    }
}

pub async fn app_choices(pool: &PgPool) -> sqlx::Result<Vec<String>> {
    let query = sqlx::query_scalar(
        "SELECT value FROM kv_meta WHERE setting_name='session_choice'
         OR (setting_name='session_choice_ended' AND expires_at>now())",
    );
    query.fetch_all(pool).await
}

pub async fn end_choice(
    pool: &PgPool,
    nonce: &str,
    expected: &str,
    card: &str,
) -> sqlx::Result<bool> {
    let query = sqlx::query(
        "WITH expired AS (
            DELETE FROM kv_meta WHERE setting_name='session_choice_ended' AND expires_at<=now()
         ), ended AS (
            DELETE FROM kv_meta WHERE setting_name='session_choice' AND scope_key=$1 AND value=$2
            RETURNING value
         ) INSERT INTO kv_meta(setting_name,scope_key,value,expires_at)
         SELECT 'session_choice_ended',$3,value,now()+interval '24 hours' FROM ended",
    );
    changed(pool, query.bind(nonce).bind(expected).bind(card)).await
}

pub fn routine_observations() -> Statement<'static> {
    sqlx::query(
        r#"
            SELECT key, value
            FROM kv_meta
            WHERE setting_name = 'routine_observation'
              AND (expires_at IS NULL OR expires_at > NOW())
            ORDER BY COALESCE(
                       NULLIF(substring(value FROM '"timestamp"[[:space:]]*:[[:space:]]*"([^"]+)"'), ''),
                       NULLIF(substring(value FROM '"last_seen_at"[[:space:]]*:[[:space:]]*"([^"]+)"'), ''),
                       NULLIF(substring(value FROM '"approved_at"[[:space:]]*:[[:space:]]*"([^"]+)"'), ''),
                       NULLIF(substring(value FROM '"dispatched_at"[[:space:]]*:[[:space:]]*"([^"]+)"'), ''),
                       ''
                     ) DESC,
                     key ASC
            LIMIT 20
            "#,
    )
}

pub(crate) async fn shared_config_initialized(pool: &PgPool) -> Result<bool, String> {
    sqlx::query_scalar(
        "SELECT count(*) = 2 FROM kv_meta WHERE key IN ('server_port', 'runtime-config')",
    )
    .fetch_one(pool)
    .await
    .map_err(|error| format!("check hub-owned shared configuration: {error}"))
}

pub async fn put_kv_meta(db: impl PgExecutor<'_>, key: &str, value: &str) -> sqlx::Result<()> {
    let query = sqlx::query(
        "INSERT INTO kv_meta (key, value) VALUES ($1, $2)
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
    );
    query.bind(key).bind(value).execute(db).await.map(drop)
}

pub(crate) async fn upsert_kv_meta(pool: &PgPool, key: &str, value: &str) -> Result<(), String> {
    put_kv_meta(pool, key, value)
        .await
        .map_err(|error| format!("upsert kv_meta {key}: {error}"))
}

pub async fn put_permanent_kv_meta(
    db: impl PgExecutor<'_>,
    key: &str,
    value: &str,
) -> sqlx::Result<()> {
    let put = sqlx::query(
        "INSERT INTO kv_meta (key,value) VALUES ($1,$2)
        ON CONFLICT (key) DO UPDATE SET value=EXCLUDED.value, expires_at=NULL",
    );
    put.bind(key).bind(value).execute(db).await.map(drop)
}

pub async fn put_kv_meta_if_absent(pool: &PgPool, key: &str, value: &str) -> sqlx::Result<bool> {
    let query = sqlx::query(
        "INSERT INTO kv_meta (key, value) VALUES ($1, $2) ON CONFLICT (key) DO NOTHING",
    );
    changed(pool, query.bind(key).bind(value)).await
}

pub async fn remember_handoff_device(
    pool: &PgPool,
    key: &str,
    target: Value,
    expires: Option<DateTime<Utc>>,
) -> sqlx::Result<()> {
    let save = sqlx::query(
        "WITH expired AS (
            DELETE FROM kv_meta WHERE setting_name='handoff_device' AND expires_at<=now()
         ) INSERT INTO kv_meta(setting_name,scope_key,value,expires_at)
           VALUES ('handoff_device',$1,$2,$3)",
    );
    let save = save.bind(key).bind(target.to_string()).bind(expires);
    save.execute(pool).await.map(drop)
}

pub async fn remote_handoff(pool: &PgPool, hash: &str) -> sqlx::Result<Option<Value>> {
    let find = sqlx::query_scalar(
        "SELECT value::jsonb FROM kv_meta
         WHERE CASE WHEN setting_name='handoff_device' AND starts_with(scope_key, $1)
                    THEN jsonb_array_length(value::jsonb)>=4
                         AND COALESCE((value::jsonb->>2)::timestamptz,'-infinity')<=now()
                    ELSE FALSE END",
    );
    find.bind(format!("{hash}:")).fetch_optional(pool).await
}

pub async fn bind_remote_handoff(pool: &PgPool, hash: &str, device: &str) -> sqlx::Result<bool> {
    let bind = sqlx::query(
        "UPDATE kv_meta SET value=jsonb_set(value::jsonb, '{4}', to_jsonb($2::text))::text
         WHERE CASE WHEN setting_name='handoff_device' AND starts_with(scope_key, $1)
                    THEN jsonb_array_length(value::jsonb)>=4
                         AND COALESCE((value::jsonb->>2)::timestamptz,'-infinity')<=now()
                         AND COALESCE(value::jsonb->>4,$2)=$2
                    ELSE FALSE END",
    );
    changed(pool, bind.bind(format!("{hash}:")).bind(device)).await
}

pub async fn claim_handoff_device(pool: &PgPool, key: &str) -> sqlx::Result<Option<String>> {
    let claim = sqlx::query_scalar(
        "UPDATE kv_meta SET value=jsonb_set(value::jsonb, '{2}', to_jsonb(clock_timestamp()+interval '15 seconds'))::text
         WHERE setting_name='handoff_device' AND scope_key=$1 AND (expires_at IS NULL OR expires_at>now())
           AND COALESCE((value::jsonb->>2)::timestamptz,'-infinity')<=now() RETURNING value",
    );
    claim.bind(key).fetch_optional(pool).await
}

pub async fn finish_handoff_device(pool: &PgPool, key: &str, claim: &str) -> sqlx::Result<bool> {
    let finish = sqlx::query(
        "DELETE FROM kv_meta WHERE setting_name='handoff_device' AND scope_key=$1 AND value=$2
         RETURNING pg_notify('adk_handoff','')",
    );
    changed(pool, finish.bind(key).bind(claim)).await
}

pub async fn forget_handoff_device(pool: &PgPool, hash: &str, agent: &str) -> sqlx::Result<bool> {
    let forget = sqlx::query(
        "DELETE FROM kv_meta
         WHERE CASE WHEN setting_name='handoff_device' AND starts_with(scope_key, $1)
                    THEN value::jsonb->>0 = $2 AND COALESCE((value::jsonb->>2)::timestamptz,'-infinity')<=now()
                    ELSE FALSE END RETURNING pg_notify('adk_handoff','')",
    );
    let forget = forget.bind(format!("{hash}:")).bind(agent);
    changed(pool, forget).await
}

pub async fn claim_handoff(pool: &PgPool, id: &str, raw: &str, local: &str) -> sqlx::Result<bool> {
    let query = sqlx::query("UPDATE kv_meta SET value='unconfirmed' WHERE setting_name='approved' AND scope_key=$1 AND value=$2
          AND NOT EXISTS (SELECT FROM intake_session_owners WHERE status='active' AND provider=$2::jsonb->1->>'provider'
          AND raw_channel_id=$2::jsonb->1->>'channel_id' AND owner_instance_id<>$3)");
    changed(pool, query.bind(id).bind(raw).bind(local)).await
}

pub async fn handoff_result(pool: &PgPool, id: &str) -> sqlx::Result<String> {
    let query = sqlx::query_scalar(
        "UPDATE kv_meta SET value=CASE WHEN value IN ('delivered','failed') THEN value ELSE 'unconfirmed' END WHERE setting_name='approved' AND scope_key=$1 RETURNING value",
    );
    query.bind(id).fetch_one(pool).await
}

pub(crate) async fn seed_decision_notices(pool: &PgPool) -> sqlx::Result<()> {
    let query = sqlx::query(
        "INSERT INTO kv_meta (key, value)
         SELECT 'decision_result_notices_since', COALESCE((
             SELECT MAX(created_at)::text FROM decision_input_events
             WHERE kind='selection' AND created_at <= NOW() - INTERVAL '24 hours'
         ), '-infinity')
         WHERE NOT EXISTS (SELECT 1 FROM kv_meta WHERE key='decision_result_notices_since')
         ON CONFLICT (key) DO NOTHING",
    );
    query.execute(pool).await.map(drop)
}

type RetainedInput = (i64, String, DateTime<Utc>, Option<String>, Option<String>);

pub(crate) async fn mark_retained_inputs(
    db: impl PgExecutor<'_>,
    start: i64,
) -> sqlx::Result<Vec<RetainedInput>> {
    let query = sqlx::query_as(
        "WITH fresh AS (
            SELECT id, target, created_at, reason_code, bot
            FROM message_outbox m WHERE source='retained_input_notice' AND created_at >= $1
            AND NOT EXISTS (SELECT 1 FROM kv_meta WHERE setting_name='workspace_ops:retained' AND scope_key=m.id::text)
         ), recorded AS (
            INSERT INTO kv_meta(setting_name,scope_key,value) SELECT 'workspace_ops:retained',id::text,'1' FROM fresh
            ON CONFLICT(key) DO NOTHING RETURNING scope_key
         ) SELECT id,target,created_at,reason_code,(SELECT owner_instance_id FROM intake_session_owners
             WHERE status='active' AND provider=bot AND raw_channel_id=substr(target,9))
           FROM fresh JOIN recorded ON id::text=scope_key ORDER BY id",
    );
    let since = DateTime::from_timestamp_micros(start);
    query.bind(since).fetch_all(db).await
}

pub(crate) async fn defer_retained(db: &mut PgConnection, ids: &[String]) -> sqlx::Result<()> {
    let query = sqlx::query(
        "DELETE FROM kv_meta WHERE setting_name='workspace_ops:retained' AND scope_key=ANY($1)",
    );
    query.bind(ids).execute(db).await.map(drop)
}

pub async fn replace_kv_meta(
    db: impl PgExecutor<'_>,
    keys: Vec<&str>,
    values: Vec<Option<String>>,
) -> sqlx::Result<()> {
    let query = sqlx::query(
        "WITH desired AS (SELECT * FROM UNNEST($1::text[], $2::text[]) AS d(key, value)),
              cleared AS (DELETE FROM kv_meta USING desired
                          WHERE kv_meta.key = desired.key AND desired.value IS NULL)
         INSERT INTO kv_meta (key, value)
         SELECT key, value FROM desired WHERE value IS NOT NULL
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, expires_at = NULL",
    );
    query.bind(keys).bind(values).execute(db).await.map(drop)
}

pub async fn record_maintenance_kv_meta(
    pool: &PgPool,
    scopes: Vec<&str>,
    values: Vec<&str>,
) -> sqlx::Result<()> {
    let query = sqlx::query(
        "INSERT INTO kv_meta (setting_name,scope_key,value)
         SELECT 'maintenance_job', u.scope, u.value FROM UNNEST($1::text[], $2::text[]) AS u(scope,value)
         ON CONFLICT (key) DO UPDATE SET value = CASE
             WHEN EXCLUDED.scope_key ~ ':(run|failure)_count$' THEN
                 CASE WHEN substring(kv_meta.value FROM '^[+-]?[0-9]{1,19}$')::numeric
                           BETWEEN -9223372036854775808 AND 9223372036854775807
                      THEN LEAST(kv_meta.value::numeric + 1, 9223372036854775807)::text
                      ELSE '1' END
             ELSE EXCLUDED.value END",
    );
    let write = query.bind(scopes).bind(values);
    write.execute(pool).await.map(drop)
}

pub async fn advance_kv_meta_time(
    db: impl PgExecutor<'_>,
    setting: Setting<'_>,
    value: &str,
) -> sqlx::Result<bool> {
    let query = sqlx::query(
        "INSERT INTO kv_meta(setting_name,scope_key,value) VALUES ($1,$2,$3)
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value
         WHERE kv_meta.value::TIMESTAMPTZ < EXCLUDED.value::TIMESTAMPTZ",
    );
    changed(db, query.bind(setting.0).bind(setting.1).bind(value)).await
}

pub async fn merge_absent_kv_meta_field(
    pool: &PgPool,
    key: &str,
    field: &str,
    text: &str,
) -> sqlx::Result<()> {
    let query = sqlx::query(
        "UPDATE kv_meta SET value = (value::jsonb || jsonb_build_object($2::text, $3::text))::text
          WHERE key = $1 AND NOT (value::jsonb ? $2::text)",
    );
    query.bind(key).bind(field).bind(text).execute(pool).await?;
    Ok(())
}

pub async fn bind_delegation_route(
    db: impl PgExecutor<'_>,
    reference: &str,
    route: Value,
) -> sqlx::Result<Option<Value>> {
    let query = sqlx::query_scalar(
        "INSERT INTO kv_meta (key, value) VALUES ($1, $2::JSONB::TEXT)
         ON CONFLICT (key) DO UPDATE SET value = kv_meta.value
          WHERE kv_meta.value::JSONB->>'origin_id' = $2::JSONB->>'origin_id'
            AND kv_meta.value::JSONB->>'requester_agent' = $2::JSONB->>'requester_agent'
            AND kv_meta.value::JSONB->>'worker_agent' = $2::JSONB->>'worker_agent'
         RETURNING value::JSONB",
    );
    query.bind(reference).bind(route).fetch_optional(db).await
}

pub async fn delete_kv_meta(db: impl PgExecutor<'_>, keys: &[&str]) -> Result<(), String> {
    let query = sqlx::query("DELETE FROM kv_meta WHERE key = ANY($1)");
    let removed = query.bind(keys).execute(db).await;
    removed.map_err(|error| format!("delete kv_meta {keys:?}: {error}"))?;
    Ok(())
}

pub async fn delete_settings(
    db: impl PgExecutor<'_>,
    names: &[&str],
    scope: &str,
) -> Result<(), String> {
    let query = sqlx::query("DELETE FROM kv_meta WHERE setting_name=ANY($1) AND scope_key=$2");
    let removed = query.bind(names).bind(scope).execute(db).await;
    removed.map(drop).map_err(|error| {
        let keys: Vec<_> = names.iter().map(|name| format!("{name}:{scope}")).collect();
        format!("delete kv_meta {keys:?}: {error}")
    })
}

pub(crate) async fn delete_kv_meta_prefix(pool: &PgPool, prefix: &str) -> Result<(), String> {
    let query = sqlx::query("DELETE FROM kv_meta WHERE starts_with(key, $1)");
    let removed = query.bind(prefix).execute(pool).await;
    removed.map_err(|error| format!("delete retired kv_meta prefix {prefix}: {error}"))?;
    Ok(())
}

pub(crate) async fn delete_waiting_rotations(
    db: impl PgExecutor<'_>,
    prefix: &str,
    max_attempts: i32,
) -> sqlx::Result<()> {
    let query = sqlx::query(
        "DELETE FROM kv_meta
         WHERE CASE WHEN setting_name='session-rotation' AND starts_with(scope_key, $1)
                    THEN (value::jsonb->>'attempts')::int < $2 ELSE FALSE END",
    );
    query
        .bind(prefix)
        .bind(max_attempts)
        .execute(db)
        .await
        .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Config, services::settings::startup::startup_reseed};

    #[tokio::test]
    async fn named_settings_keep_values_and_expiry_across_mixed_versions_pg() {
        use crate::db::postgres::{POSTGRES_MIGRATOR, connect_test_pool};
        let db = crate::db::test_postgres_db::TestPostgresDb::create_empty().await;
        let pool = connect_test_pool(&db.database_url, "named settings upgrade")
            .await
            .unwrap();
        POSTGRES_MIGRATOR
            .run_to(20261228112000, &pool)
            .await
            .unwrap();
        let settings = [
            ("approved", "handoff:42"),
            ("session_choice", "nonce"),
            ("routine-display", "r"),
            ("routine_observation", "source:topic"),
            ("channel_pref:terminal", "7"),
            ("channel_pref:terminal_move", "7"),
            ("agy_window", "42"),
            ("channel_pref:tuimode", "7"),
            ("discord_usage_footer", "7"),
            ("discord:last_session", "bot:7"),
            ("agy_conversation", "a:b"),
            ("turn_end_wip_warning", "codex:7"),
            ("session-rotation", "7:origin:a"),
            ("workspace_ops:retained", "1"),
            ("workspace_ops:input", "id"),
            ("workspace_ops:errors", "node:1"),
            ("dlg:ref", "id"),
            ("maintenance_job", "job:node:run_count"),
            ("github_sync.open_issues_refreshed_at", "org/repo"),
        ];
        for (name, id) in settings {
            let insert = sqlx::query(
                "INSERT INTO kv_meta(key,value,expires_at) VALUES ($1,$2,'2026-03-01')",
            );
            insert
                .bind(format!("{name}:{id}"))
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
        }
        sqlx::query("INSERT INTO kv_meta(key,value) VALUES ('sessionXchoice:nonce',NULL),('workspace_ops:retained','3')")
            .execute(&pool).await.unwrap();
        let snapshot = || {
            let rows = sqlx::query_scalar::<_, Value>(
                "SELECT jsonb_agg(jsonb_build_array(key,value,expires_at) ORDER BY key) FROM kv_meta",
            );
            rows.fetch_one(&pool)
        };
        let before = snapshot().await.unwrap();
        POSTGRES_MIGRATOR.run(&pool).await.unwrap();
        assert_eq!(snapshot().await.unwrap(), before);
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM kv_meta WHERE setting_name IS NOT NULL")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count as usize, settings.len());
        for (name, id) in settings {
            assert_eq!(
                Setting(name, id).read(&pool).await.unwrap().as_deref(),
                Some(id)
            );
        }
        put_kv_meta(&pool, "session_choice:nonce", "old")
            .await
            .unwrap();
        assert!(
            !change_choice(&pool, "nonce", "nonce", Some("stale"))
                .await
                .unwrap()
        );
        assert!(
            change_choice(&pool, "nonce", "old", Some("new"))
                .await
                .unwrap()
        );
        assert_eq!(
            value(&pool, "session_choice:nonce")
                .await
                .unwrap()
                .as_deref(),
            Some("new")
        );
        put_kv_meta(&pool, "channel_pref:terminal:8", "rex")
            .await
            .unwrap();
        let terminal = Setting("channel_pref:terminal", "8");
        assert_eq!(terminal.read(&pool).await.unwrap().as_deref(), Some("rex"));
        let mut tx = pool.begin().await.unwrap();
        terminal.put(&mut *tx, "hc", false).await.unwrap();
        tx.rollback().await.unwrap();
        assert_eq!(terminal.read(&pool).await.unwrap().as_deref(), Some("rex"));
        insert_choice(&pool, "second", "first").await.unwrap();
        insert_choice(&pool, "second", "later").await.unwrap();
        assert_eq!(
            value(&pool, "session_choice:second")
                .await
                .unwrap()
                .as_deref(),
            Some("first")
        );
        for (name, id) in [("agy_window", "42"), ("channel_pref:terminal_move", "7")] {
            let key = format!("{name}:{id}");
            let setting = Setting(name, id);
            put_kv_meta(&pool, &key, "old").await.unwrap();
            assert_eq!(setting.read(&pool).await.unwrap().as_deref(), Some("old"));
            setting.put(&pool, "new", false).await.unwrap();
            let raw: (String, bool) = sqlx::query_as(
                "SELECT value, expires_at='2026-03-01'::timestamptz FROM kv_meta WHERE key=$1",
            )
            .bind(&key)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(raw, ("new".into(), true));
        }
        for (scope, raw) in [
            ("7:origin:a", r#"{"attempts":0}"#),
            ("7:capped", r#"{"attempts":3}"#),
            ("77:origin", "not JSON"),
        ] {
            Setting("session-rotation", scope)
                .put(&pool, raw, false)
                .await
                .unwrap();
        }
        delete_waiting_rotations(&pool, "7:", 3).await.unwrap();
        assert_eq!(
            Setting("session-rotation", "7:origin:a")
                .read(&pool)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            Setting("session-rotation", "7:capped")
                .read(&pool)
                .await
                .unwrap()
                .as_deref(),
            Some(r#"{"attempts":3}"#)
        );
        assert_eq!(
            Setting("session-rotation", "77:origin")
                .read(&pool)
                .await
                .unwrap()
                .as_deref(),
            Some("not JSON")
        );
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn handoff_retention_only_retires_expired_requests_pg() {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        assert!(insert_discord_handoff(&pool, "past", "old").await.unwrap());
        assert!(
            !insert_discord_handoff(&pool, "past", "duplicate")
                .await
                .unwrap()
        );
        sqlx::query(
            "UPDATE kv_meta SET expires_at=NOW() WHERE setting_name='discord_handoff'
            AND scope_key='past' AND expires_at > NOW()+interval '1 day'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(insert_discord_handoff(&pool, "live", "next").await.unwrap());
        assert_eq!(
            Setting("discord_handoff", "past")
                .read(&pool)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            Setting("discord_handoff", "live")
                .read(&pool)
                .await
                .unwrap()
                .as_deref(),
            Some("next")
        );
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn startup_reseed_removes_retired_keys_and_literal_prefixes_pg() {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let retired = [
            "merge_automation_enabled",
            "merge_strategy",
            "merge_strategy_mode",
            "merge_allowed_authors",
            "maxReviewRounds",
            "maxChainDepth",
            "inProgressStaleMin",
            "requestedAckTimeoutMin",
            "long_turn_alert_interval_min",
            "health_port",
            "test_tier_write",
            "kanban_manager_channel_id",
            "merge_strategy_mode:card:one",
            "merge_strategy_mode:card:two",
            "merge_strategy_mode:card:",
            "escalation_thread:one",
            "escalation_thread:two",
            "escalation_thread:",
        ];
        let retained = [
            "max_review_rounds",
            "merge_strategy_mode:cards:keep",
            "merge_strategy_mode:card",
            "merge_strategy_mode_extra",
            "escalation_other:keep",
            "escalation_thread",
            "mergeXstrategyXmode:card:keep",
            "escalationXthread:keep",
        ];
        for key in retired.iter().chain(&retained) {
            upsert_kv_meta(&pool, key, "7").await.unwrap();
        }
        let config = Config::default();
        for _ in 0..2 {
            startup_reseed(&pool, &config).await.unwrap();
            for key in retired {
                let value: Option<String> =
                    sqlx::query_scalar("SELECT value FROM kv_meta WHERE key = $1")
                        .bind(key)
                        .fetch_optional(&pool)
                        .await
                        .unwrap();
                assert_eq!(value, None, "retired key {key} must be deleted at boot");
            }
            for key in retained {
                let value: String = sqlx::query_scalar("SELECT value FROM kv_meta WHERE key = $1")
                    .bind(key)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                assert_eq!(value, "7", "adjacent/live key {key} must survive boot");
            }
        }
        pool.close().await;
        db.drop().await;
    }
}
