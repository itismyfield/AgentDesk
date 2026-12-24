use serde_json::Value;
use sqlx::PgPool;

use crate::db::intake_outbox::pre_accept_sweep::{
    Preparation, lock_exhausted, prepare_locked, record_exhausted_notice,
};
use crate::db::intake_outbox::{FailedPreAcceptSweepOutcome, IntakeOutboxRow};
use crate::domain::cluster_policy::ExecutionRequirements;
use crate::services::message_outbox::{OutboxEnqueueError, forward_exhausted};

pub async fn sweep_failed_pre_accept_once(
    pool: &PgPool,
    max_attempts_per_message: u32,
    worker_lease_ttl_secs: u64,
    retry_authorization_secs: Option<u64>,
) -> Result<FailedPreAcceptSweepOutcome, sqlx::Error> {
    let tx = pool.begin().await?;
    let (tx, outcome) = match prepare_locked(
        tx,
        max_attempts_per_message,
        worker_lease_ttl_secs,
        retry_authorization_secs,
    )
    .await?
    {
        Preparation::Early { tx, outcome } => (tx, outcome),
        Preparation::Ready(prepared) => {
            let selected = select_target_index(prepared.source(), prepared.targets())?;
            (*prepared).finish_locked(selected).await?
        }
    };
    tx.commit().await?;
    Ok(outcome)
}

pub async fn notify_exhausted_once(
    pool: &PgPool,
    retry: Option<(u32, u64)>,
) -> Result<Option<i64>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let Some(row) = lock_exhausted(&mut tx, retry).await? else {
        tx.commit().await?;
        return Ok(None);
    };
    let notice = forward_exhausted::enqueue_on_tx(&mut tx, &row)
        .await
        .map_err(|error| match error {
            OutboxEnqueueError::Database(error) => error,
            other => sqlx::Error::Protocol(format!("{other:?}")),
        })?;
    record_exhausted_notice(&mut tx, row.id, notice).await?;
    tx.commit().await?;
    tracing::warn!(
        outbox_id = row.id,
        channel_id = row.channel_id,
        user_msg_id = row.user_msg_id,
        attempt_no = row.attempt_no,
        "[cluster] forwarded intake exhausted its retries; asked for a resend"
    );
    Ok(Some(row.id))
}

fn select_target_index(
    source: &IntakeOutboxRow,
    targets: &[Value],
) -> Result<Option<usize>, sqlx::Error> {
    let requirements = ExecutionRequirements::parse(source.execution_requirements.clone())
        .map_err(sqlx::Error::Protocol)?;
    let auth_profile = super::readiness::expected_auth_profile(
        &source.provider,
        &source.channel_id,
        &source.agent_id,
    );
    let selected = targets.iter().position(|node| {
        requirements.intake_reasons(node).is_empty()
            && (source.attachment_refs.as_array().is_some_and(Vec::is_empty)
                || crate::domain::cluster_policy::supports_attachment_transfer(node))
            && super::readiness::evaluate_declared(node, &source.provider, &auth_profile).eligible
    });
    Ok(selected.filter(|index| targets[*index]["instance_id"].as_str().is_some()))
}

#[cfg(test)]
mod tests;
