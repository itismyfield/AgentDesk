use axum::http::HeaderMap;
use sqlx::PgPool;

pub(in crate::services) fn trimmed_header_value<'a>(
    headers: &'a HeaderMap,
    name: &str,
) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

pub async fn resolve_requesting_agent_id_with_pg(
    pool: &PgPool,
    headers: &HeaderMap,
) -> Option<String> {
    if let Some(agent_id) = trimmed_header_value(headers, "x-agent-id") {
        return crate::db::agents::resolve_existing_agent_id_with_pg(pool, agent_id)
            .await
            .or_else(|| Some(agent_id.to_string()));
    }

    match trimmed_header_value(headers, "x-channel-id") {
        Some(channel_id) => {
            crate::db::agents::resolve_agent_id_from_channel_id_with_pg(pool, channel_id).await
        }
        None => None,
    }
}
