use crate::services::discord::internal_api;
use std::time::Instant;

pub(in crate::services::discord) async fn read_before<T, E>(
    deadline: Option<Instant>,
    query: impl Future<Output = Result<T, E>>,
) -> Option<T> {
    let Some(deadline) = deadline else {
        return query.await.ok();
    };
    if Instant::now() >= deadline {
        return None;
    }
    match tokio::time::timeout_at(deadline.into(), query).await {
        Ok(result) if Instant::now() < deadline => result.ok(),
        _ => None,
    }
}

pub(in crate::services::discord) async fn peek(
    pool: Option<&sqlx::PgPool>,
    key: &str,
    deadline: Option<Instant>,
) -> Option<String> {
    read_before(deadline, internal_api::get_kv_value_async(pool, key))
        .await
        .flatten()
}
