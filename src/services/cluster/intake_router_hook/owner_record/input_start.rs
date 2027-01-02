use super::{OwnerIdentity, custody};
use crate::db::replay_disposition::write;
use crate::domain::intake_identity::InputWriter;
use sqlx::PgPool;

#[derive(sqlx::FromRow)]
pub struct StoredDelivery {
    pub id: i64,
    pub routing_state: String,
    pub target_instance_id: String,
    matches_input: bool,
    pub waiting: bool,
    pub writer_waiting: bool,
    pub local: bool,
    pub done: bool,
}

impl StoredDelivery {
    fn checked(stored: Option<Self>) -> Result<Option<Self>, sqlx::Error> {
        if stored.as_ref().is_some_and(|row| !row.matches_input) {
            return Err(sqlx::Error::Protocol(
                "routed input source or body changed".into(),
            ));
        }
        Ok(stored)
    }

    pub fn waiting_on_peer(&self, local: &str) -> bool {
        self.waiting && !self.local && self.target_instance_id != local
    }
}

pub async fn peer_holds_source(
    pool: &PgPool,
    input: &write::CanonicalInput,
    local: &str,
    writer: fn(&str, &str, &str) -> InputWriter,
) -> Result<bool, sqlx::Error> {
    let row = admit_on(pool, input, None, None, writer).await?;
    Ok(row.is_some_and(|row| row.matches_input && row.waiting_on_peer(local)))
}

async fn lock_source(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    input: &write::CanonicalInput,
    enqueue: bool,
) -> Result<(), sqlx::Error> {
    if input.request_key.starts_with("discord:")
        && !enqueue
        && let Some(raw) = crate::db::postgres::shared_config::Setting("channel_ai", &input.channel)
            .lock_preference(tx)
            .await?
    {
        let state: serde_json::Value =
            serde_json::from_str(&raw).map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
        if !crate::db::agents::allows_channel_input(&state, input.provider.as_str()) {
            return Err(sqlx::Error::Protocol(
                "channel AI assignment changed before start".into(),
            ));
        }
    }
    let id = OwnerIdentity::new(&input.provider, &input.channel);
    custody::lock(tx, &id).await?;
    Ok(())
}

pub async fn admit_source(
    pool: &PgPool,
    input: &write::CanonicalInput,
    worker: Option<(i64, bool)>,
    front: Option<(serde_json::Value, bool)>,
    writer: fn(&str, &str, &str) -> InputWriter,
) -> Result<Option<StoredDelivery>, sqlx::Error> {
    if front.is_some() || worker.is_some() {
        let mut tx = pool.begin().await?;
        lock_source(&mut tx, input, matches!(worker, Some((_, true)))).await?;
        let row = StoredDelivery::checked(admit_on(&mut *tx, input, worker, front, writer).await?)?;
        tx.commit().await?;
        Ok(row)
    } else {
        StoredDelivery::checked(admit_on(pool, input, worker, front, writer).await?)
    }
}

pub async fn admit_busy(
    pool: &PgPool,
    inputs: impl Iterator<Item = (write::CanonicalInput, serde_json::Value)>,
    writer: fn(&str, &str, &str) -> InputWriter,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    for (input, key) in inputs {
        lock_source(&mut tx, &input, false).await?;
        let row = admit_on(&mut *tx, &input, None, Some((key, false)), writer).await?;
        if StoredDelivery::checked(row)?.is_some_and(|row| !row.local) {
            return Err(sqlx::Error::Protocol("busy input custody changed".into()));
        }
    }
    tx.commit().await
}

async fn admit_on(
    db: impl sqlx::PgExecutor<'_>,
    input: &write::CanonicalInput,
    worker: Option<(i64, bool)>,
    front: Option<(serde_json::Value, bool)>,
    writer: fn(&str, &str, &str) -> InputWriter,
) -> Result<Option<StoredDelivery>, sqlx::Error> {
    let (front, preparing) = front.unzip();
    let (delivery, enqueue) = worker.unzip();
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let (unmanaged, generation) = match writer(&input.provider, &input.channel, &local) {
        InputWriter::Unmanaged => (true, None),
        InputWriter::Managed(generation) => (false, generation),
    };
    let query = sqlx::query_as(
        "WITH delivery AS (
           SELECT d.id,d.routing_state,d.status,d.target_instance_id,r.id AS receipt,r.replay_disposition,r.replay_preserved,
             ($11 OR (d.owner_generation=$12::bigint) IS TRUE) AS writer_ready,
             (r.replay_source_message_ids=$2 AND r.user_text=$3 AND r.provider=$4 AND r.channel_id=$5) AS matches_input,
             jsonb_build_object('delivery',d.id,'owner',d.owner_instance_id,'generation',d.owner_generation,'front',$6::jsonb) AS binding,
             EXISTS(SELECT 1 FROM intake_session_owners o WHERE o.provider=d.provider AND o.raw_channel_id=d.channel_id
               AND o.owner_instance_id=$7 AND d.target_instance_id=$7 AND d.owner_instance_id=$7
               AND o.generation=d.owner_generation AND o.status='active' AND o.routing_cleanup IS NULL) AS owned
           FROM intake_outbox r JOIN intake_outbox d ON r.id=d.routing_receipt_id AND r.provider=d.provider AND r.channel_id=d.channel_id
           WHERE r.replay_request_key=$1 AND ($8::bigint IS NULL OR d.id=$8)
           FOR UPDATE OF r, d
         ), eligible AS (
           SELECT * FROM delivery WHERE matches_input AND owned AND writer_ready AND routing_state='admitted'
             AND (($8 IS NOT NULL AND status='spawned') OR ($6 IS NOT NULL AND status IN ('spawned','done')))
         ), queued AS (
           UPDATE intake_outbox r SET replay_preserved=r.replay_preserved || jsonb_build_object('queued',e.binding)
           FROM eligible e WHERE $10 AND r.id=e.receipt AND r.replay_disposition='registered_not_started'
         ), started AS (
           UPDATE intake_outbox r SET replay_disposition=CASE WHEN $13 THEN 'registered_not_started' ELSE 'started_unclassified' END, replay_owner_incarnation=$9,
             replay_preserved=r.replay_preserved || jsonb_build_object('projection',jsonb_build_object(
               'nonce',r.replay_episode_nonce,'binding',e.binding))
           FROM eligible e WHERE NOT $10 AND r.id=e.receipt AND r.replay_disposition='registered_not_started' RETURNING r.id
         ), completed AS (
           UPDATE intake_outbox d SET status='done', completed_at=NOW()
           FROM started s WHERE $6 IS NOT NULL AND d.routing_receipt_id=s.id AND d.status='spawned'
         )
         SELECT id,routing_state,target_instance_id,matches_input,status='done' AS done,
           (owned AND NOT writer_ready AND status IN ('spawned','done') AND
             (replay_disposition='registered_not_started' OR replay_disposition='started_unclassified' AND replay_preserved #> '{projection,binding}'=binding)) IS TRUE AS writer_waiting,
           (replay_disposition='registered_not_started' AND
             (routing_state='held' OR routing_state='admitted' AND
               (status IN ('pending','claimed','accepted','spawned') OR status='done' AND
                replay_preserved->'queued'=(binding || jsonb_build_object('front',NULL))))) IS TRUE AS waiting,
           EXISTS(SELECT 1 FROM started) OR EXISTS(SELECT 1 FROM eligible WHERE ($10 AND replay_disposition='registered_not_started')
             OR ($6 IS NOT NULL AND replay_disposition='started_unclassified' AND replay_preserved #> '{projection,binding}'=binding)) AS local
         FROM delivery")
        .bind(&input.request_key).bind(&input.sources).bind(&input.original_text).bind(&input.provider).bind(&input.channel)
        .bind(&front).bind(local).bind(delivery).bind(crate::services::cluster::readiness::boot_id()).bind(enqueue.unwrap_or(false)).bind(unmanaged).bind(generation).bind(preparing.unwrap_or(false));
    query.fetch_optional(db).await
}
