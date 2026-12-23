use crate::domain::provider::ProviderKind;

pub fn normalized_provider_session(session: &str) -> String {
    let session = session.trim();
    uuid::Uuid::parse_str(session).map_or_else(|_| session.to_lowercase(), |uuid| uuid.to_string())
}

fn provider_session_spellings(session: &str) -> Vec<String> {
    match uuid::Uuid::parse_str(session.trim()) {
        Ok(uuid) => vec![
            uuid.to_string(),
            uuid.simple().to_string(),
            uuid.braced().to_string(),
            uuid.urn().to_string(),
        ],
        Err(_) => vec![normalized_provider_session(session)],
    }
}

pub(super) async fn lock_provider_session(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    session: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text, 9054))")
        .bind(normalized_provider_session(session))
        .execute(&mut **tx)
        .await
        .map(drop)
}

pub async fn provider_session_bound_elsewhere_pg<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    session_id: Option<i64>,
    provider: Option<&ProviderKind>,
    target: &str,
) -> Result<bool, sqlx::Error> {
    let owners = sqlx::query_as::<_, (Option<String>, Option<String>)>(
        "SELECT provider, session_key FROM sessions
         WHERE id IS DISTINCT FROM $1 AND (LOWER(BTRIM(claude_session_id)) = ANY($2)
                          OR LOWER(BTRIM(raw_provider_session_id)) = ANY($2))",
    )
    .bind(session_id)
    .bind(provider_session_spellings(target))
    .fetch_all(executor)
    .await?;
    Ok(owners.into_iter().any(|(stored, key)| {
        crate::domain::session_identity::naming::recorded_provider(
            stored.as_deref(),
            key.as_deref(),
        )
        .zip(provider)
        .is_none_or(|(stored, provider)| stored == *provider)
    }))
}
