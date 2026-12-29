use crate::domain::intake_identity::OwnerIdentity;
use sqlx::{Postgres, Transaction};

pub async fn lock(
    tx: &mut Transaction<'_, Postgres>,
    id: &OwnerIdentity,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(id.advisory_key())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(crate) enum Acquisition<'a> {
    Local(i64),
    Successor(i64),
    Existing(&'a serde_json::Value),
    External,
}

pub(crate) async fn insert_owner(
    tx: &mut Transaction<'_, Postgres>,
    id: &OwnerIdentity,
    node: &str,
    source: Acquisition<'_>,
) -> sqlx::Result<u64> {
    let (generation, adopted, evidence) = match source {
        Acquisition::Local(generation) | Acquisition::Successor(generation) => {
            (generation, false, None)
        }
        Acquisition::Existing(binding) => (0, true, Some(serde_json::json!({"binding": binding}))),
        Acquisition::External => (1, true, None),
    };
    let insert = "INSERT INTO intake_session_owners
        (provider, raw_channel_id, owner_instance_id, generation, status, adopted_from_session, routing_adoption)
        VALUES ($1, $2, $3, $4, 'active', $5, $6)";
    let sql = if matches!(source, Acquisition::Successor(_)) {
        format!("{insert} ON CONFLICT (provider, raw_channel_id, generation) DO NOTHING")
    } else {
        insert.to_owned()
    };
    let inserted = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id.provider())
        .bind(id.raw_channel_id())
        .bind(node)
        .bind(generation)
        .bind(adopted)
        .bind(evidence)
        .execute(&mut **tx)
        .await?;
    Ok(inserted.rows_affected())
}
