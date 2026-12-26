use super::{OwnerIdentity, custody};
use crate::db::replay_disposition::write;
use sqlx::PgPool;

pub async fn start_delivery(
    pool: &PgPool,
    input: &write::CanonicalInput,
    delivery: i64,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let id = OwnerIdentity::new(&input.provider, &input.channel);
    custody::lock(&mut tx, &id).await?;
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let started = sqlx::query(
        "UPDATE intake_outbox r SET replay_disposition='started_unclassified', replay_owner_incarnation=$8,
           replay_preserved=r.replay_preserved || jsonb_build_object('projection',jsonb_build_object(
             'nonce',r.replay_episode_nonce,'binding',jsonb_build_object('delivery',d.id,'owner',d.owner_instance_id,'generation',d.owner_generation)))
         FROM intake_outbox d JOIN intake_session_owners o ON o.provider=d.provider AND o.raw_channel_id=d.channel_id
           AND o.owner_instance_id=d.owner_instance_id AND o.generation=d.owner_generation AND o.status='active' AND o.routing_cleanup IS NULL
         WHERE d.id=$1 AND d.routing_state='admitted' AND d.status='spawned' AND d.target_instance_id=$2 AND d.owner_instance_id=$2
           AND r.id=d.routing_receipt_id AND r.provider=d.provider AND r.channel_id=d.channel_id
           AND r.replay_disposition='registered_not_started' AND r.replay_request_key=$3
           AND r.replay_source_message_ids=$4 AND r.user_text=$5 AND r.provider=$6 AND r.channel_id=$7")
        .bind(delivery).bind(local).bind(&input.request_key).bind(&input.sources).bind(&input.original_text)
        .bind(&input.provider).bind(&input.channel)
        .bind(crate::services::cluster::readiness::boot_id()).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(started.rows_affected() == 1)
}
