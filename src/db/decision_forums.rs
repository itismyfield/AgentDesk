use sqlx::PgPool;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForumState {
    Ready(String),
    CreateMayHaveSent,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForumRow {
    pub forum_name: String,
    pub state: ForumState,
}

pub async fn load(
    pool: &PgPool,
    guild_id: u64,
    category_id: u64,
) -> Result<Option<ForumRow>, sqlx::Error> {
    load_key(pool, guild_id, &category_id.to_string()).await
}

pub async fn load_key(
    pool: &PgPool,
    guild_id: u64,
    key: &str,
) -> Result<Option<ForumRow>, sqlx::Error> {
    let row: Option<(String, String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT forum_name, state, forum_id, error FROM decision_forums
         WHERE guild_id = $1 AND category_id = $2",
    )
    .bind(guild_id.to_string())
    .bind(key)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(forum_name, state, forum_id, error)| ForumRow {
        forum_name,
        state: match (state.as_str(), forum_id) {
            ("ready", Some(id)) => ForumState::Ready(id),
            ("create_may_have_sent", _) => ForumState::CreateMayHaveSent,
            _ => ForumState::Failed(error.unwrap_or_default()),
        },
    }))
}

pub async fn store(
    pool: &PgPool,
    guild_id: u64,
    category_id: u64,
    forum_name: &str,
    state: &ForumState,
) -> Result<(), sqlx::Error> {
    store_key(pool, guild_id, &category_id.to_string(), forum_name, state).await
}

pub async fn store_key(
    pool: &PgPool,
    guild_id: u64,
    key: &str,
    forum_name: &str,
    state: &ForumState,
) -> Result<(), sqlx::Error> {
    store_key_preserving(pool, guild_id, key, forum_name, state, (&[], &[])).await
}

pub async fn store_key_preserving(
    pool: &PgPool,
    guild_id: u64,
    key: &str,
    forum_name: &str,
    state: &ForumState,
    preserve: (&[String], &[String]),
) -> Result<(), sqlx::Error> {
    let (state, forum_id, error) = match state {
        ForumState::Ready(id) => ("ready", Some(id.as_str()), None),
        ForumState::CreateMayHaveSent => ("create_may_have_sent", None, None),
        ForumState::Failed(error) => ("failed", None, Some(error.as_str())),
    };
    let guild_id = guild_id.to_string();
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("decision_forum_store:{guild_id}"))
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE decision_forums SET category_id = '@old:' || forum_id, updated_at = NOW()
         WHERE guild_id = $1 AND category_id = $2 AND state = 'ready'
             AND forum_id IS DISTINCT FROM $3",
    )
    .bind(&guild_id)
    .bind(key)
    .bind(forum_id)
    .execute(&mut *tx)
    .await?;
    if let Some(id) = forum_id {
        sqlx::query(
            "DELETE FROM decision_forums
             WHERE guild_id = $1 AND category_id = '@old:' || $2 AND forum_id = $2",
        )
        .bind(&guild_id)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO decision_forums (guild_id, category_id, forum_name, state, forum_id, error)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (guild_id, category_id) DO UPDATE SET forum_name = EXCLUDED.forum_name,
             state = EXCLUDED.state, forum_id = EXCLUDED.forum_id, error = EXCLUDED.error,
             updated_at = NOW()",
    )
    .bind(&guild_id)
    .bind(key)
    .bind(forum_name)
    .bind(state)
    .bind(forum_id)
    .bind(error)
    .execute(&mut *tx)
    .await?;
    if !preserve.0.is_empty() {
        sqlx::query(
            "INSERT INTO decision_forums (guild_id, category_id, forum_name, state, forum_id)
             SELECT $1, '@old:' || f.id, f.name, 'ready', f.id
             FROM unnest($2::text[], $3::text[]) AS f(id, name)
             WHERE EXISTS (
                 SELECT 1 FROM decision_publications p
                 WHERE p.place = 'forum' AND p.forum_id = f.id
             )
               AND NOT EXISTS (SELECT 1 FROM decision_forums d WHERE d.forum_id = f.id)
             ON CONFLICT DO NOTHING",
        )
        .bind(&guild_id)
        .bind(preserve.0)
        .bind(preserve.1)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}
