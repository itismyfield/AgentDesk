use std::collections::HashSet;

use anyhow::{Result, anyhow};
use sqlx::PgPool;

pub fn normalize_script_ref(script_ref: &str) -> Option<String> {
    let normalized = script_ref.trim().replace('\\', "/");
    (!normalized.is_empty()).then_some(normalized)
}

pub async fn registered_routine_script_refs(pool: &PgPool) -> Result<HashSet<String>> {
    let refs: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT script_ref FROM routines WHERE script_ref IS NOT NULL")
            .fetch_all(pool)
            .await
            .map_err(|e| anyhow!("list registered routine script refs: {e}"))?;
    Ok(refs.into_iter().collect())
}
