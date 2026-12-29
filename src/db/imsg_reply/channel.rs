use super::*;
use serde_json::json;

pub async fn confirm(pool: &PgPool, data: &Value) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    let person = data["person"].as_i64().ok_or(sqlx::Error::RowNotFound)?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(person)
        .execute(&mut *tx)
        .await?;
    let key = data["origin"].as_str().ok_or(sqlx::Error::RowNotFound)?;
    let inserted = sqlx::query(
        "INSERT INTO imsg_reply_obligations
         (origin_id,agent_id,channel_id,person_id,request_hash,expires_at,admission,admission_kind,
          admission_result,delivery_confirmed,admitted_turn_id,queued_message_id)
         VALUES ($1,$2::jsonb->>'agent',$2->>'channel_id',$3,$2->>'hash',now()+interval '24 hours',
                 'admitted','queued',$2,true,$2->>'turn',$2->>'message')
         ON CONFLICT (origin_id) DO NOTHING",
    )
    .bind(key)
    .bind(data)
    .bind(person)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if inserted == 0 {
        sqlx::query(
            "SELECT 1 FROM imsg_reply_obligations WHERE origin_id=$1 AND admission_result=$2",
        )
        .bind(key)
        .bind(data)
        .fetch_one(&mut *tx)
        .await?;
    } else if data["busy"] == true {
        sqlx::query(
            "INSERT INTO imsg_reply_actions(id,origin_id,purpose,action_key,receipt)
             SELECT $1,$2,'progress','channel',$3 WHERE NOT EXISTS (
              SELECT 1 FROM imsg_reply_actions a JOIN imsg_reply_obligations o USING(origin_id)
              WHERE o.person_id=$4 AND o.resolution='open' AND a.purpose='progress' AND a.action_key='channel'
              AND NOT EXISTS (SELECT 1 FROM imsg_reply_actions f WHERE f.origin_id=a.origin_id
                AND f.purpose='final' AND f.action_key='channel'))")
            .bind(Uuid::new_v4()).bind(key).bind(json!({"body":"하던 일이 끝나면 답할게요"}))
            .bind(person).execute(&mut *tx).await?;
    }
    tx.commit().await
}

pub async fn pending(pool: &PgPool) -> sqlx::Result<Vec<Obligation>> {
    sqlx::query_as(
        "SELECT o.* FROM imsg_reply_obligations o WHERE resolution='open'
      AND admission_result->>'channel'='true'
      AND NOT EXISTS (SELECT 1 FROM imsg_reply_actions a WHERE o.origin_id=a.origin_id
        AND a.purpose='final' AND a.action_key='channel') ORDER BY opened_at",
    )
    .fetch_all(pool)
    .await
}

pub async fn answer(pool: &PgPool, origin: &str, body: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO imsg_reply_actions(id,origin_id,purpose,action_key,receipt)
          VALUES ($1,$2,'final','channel',$3) ON CONFLICT DO NOTHING",
    )
    .bind(Uuid::new_v4())
    .bind(origin)
    .bind(json!({"body":body}))
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn next_send(pool: &PgPool) -> sqlx::Result<Option<Value>> {
    sqlx::query_scalar(
        "WITH candidate AS (
           SELECT a.id,o.person_id,o.admission_result FROM imsg_reply_actions a
           JOIN imsg_reply_obligations o USING(origin_id)
           WHERE o.resolution='open' AND a.action_key='channel' AND a.status IN ('claimed','unknown')
           ORDER BY a.claimed_at, a.purpose='final' LIMIT 1 FOR UPDATE OF a)
         UPDATE imsg_reply_actions a SET claimed_at=clock_timestamp(),status='unknown'
         FROM candidate c WHERE c.id=a.id
         RETURNING a.receipt || jsonb_build_object('id',a.id,'person',c.person_id,
            'target',c.admission_result->'target')")
        .fetch_optional(pool).await
}

pub async fn sent(pool: &PgPool, id: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "WITH done AS (
           UPDATE imsg_reply_actions SET sent_at=now(),status='sent'
           WHERE id=$1 AND action_key='channel' AND status='unknown' RETURNING origin_id,purpose)
         UPDATE imsg_reply_obligations o SET resolution='replied',closed_at=now()
         FROM done WHERE done.origin_id=o.origin_id AND done.purpose='final'",
    )
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn active(pool: &PgPool, channel: u64, message: u64) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM imsg_reply_obligations WHERE channel_id=$1
        AND queued_message_id=$2 AND admission_result->>'channel'='true')",
    )
    .bind(channel.to_string())
    .bind(message.to_string())
    .fetch_one(pool)
    .await
}
