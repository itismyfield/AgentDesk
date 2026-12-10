//! Accepted custody preserves the launch barrier; only actual observer evidence may settle it.
use super::*;
use crate::services::discord::health::health_port::owner_input::{OwnerInput, owner_input_actor};
use crate::services::discord::health::health_port::published_runtime_registry;
use crate::services::turn_orchestrator::ChannelMailboxHandle;
use crate::services::turn_orchestrator::{HeadlessTurnStartOutcome, HeadlessTurnStartStatus};

pub(super) use disposition::AgentTurnStartDisposition;

mod disposition {
    #[derive(Debug)]
    pub enum AgentTurnStartDisposition {
        Started,
        Accepted,
        Pending,
        Consumed(String),
        SnapshotInvalid(String),
    }
}

pub(super) fn start_disposition(
    status: HeadlessTurnStartStatus,
    turn_id: &str,
) -> AgentTurnStartDisposition {
    match status {
        HeadlessTurnStartStatus::Accepted => AgentTurnStartDisposition::Accepted,
        HeadlessTurnStartStatus::Started => AgentTurnStartDisposition::Started,
        HeadlessTurnStartStatus::Consumed => AgentTurnStartDisposition::Consumed(turn_id.into()),
    }
}

pub(super) async fn consume_start(
    pool: &PgPool,
    fire: &ClaimedFire,
    turn_id: &str,
    outcome: HeadlessTurnStartOutcome,
) -> AgentTurnStartDisposition {
    let disposition = start_disposition(outcome.status, turn_id);
    match disposition {
        AgentTurnStartDisposition::Accepted | AgentTurnStartDisposition::Pending => {
            release_to_poller(pool, fire, turn_id).await;
            return disposition;
        }
        AgentTurnStartDisposition::Consumed(_) | AgentTurnStartDisposition::SnapshotInvalid(_) => {
            return disposition;
        }
        AgentTurnStartDisposition::Started => {}
    }
    // A post-start mismatch or failed acknowledgement never re-arms a committed launch.
    if outcome.turn_id != turn_id {
        tracing::error!(
            expected_turn_id = turn_id,
            actual_turn_id = outcome.turn_id,
            "[smsg] started turn id mismatched its reservation; leaving launch committed and fail-closed"
        );
    } else {
        match db::mark_delivery_agent_turn_started_pg(
            pool,
            &fire.message.id,
            &fire.delivery_id,
            &fire.claim_token,
            turn_id,
            LEASE_SECS,
        )
        .await
        {
            Ok(true) => {}
            Ok(false) => tracing::warn!(
                delivery_id = fire.delivery_id,
                turn_id,
                "[smsg] launched turn could not record its runtime acknowledgement; launch remains fail-closed"
            ),
            Err(error) => tracing::warn!(
                delivery_id = fire.delivery_id,
                turn_id,
                "[smsg] failed to record runtime acknowledgement; launch remains fail-closed: {error}"
            ),
        }
    }
    release_to_poller(pool, fire, turn_id).await;
    disposition
}

async fn release_to_poller(pool: &PgPool, fire: &ClaimedFire, turn_id: &str) {
    match db::release_agent_delivery_to_poller_pg(pool, &fire.delivery_id, &fire.claim_token).await
    {
        Ok(true) => {}
        Ok(false) => tracing::warn!(
            delivery_id = fire.delivery_id,
            turn_id,
            "[smsg] started turn could not be released to poller; lease adoption will recover it"
        ),
        Err(error) => tracing::warn!(
            delivery_id = fire.delivery_id,
            turn_id,
            "[smsg] failed to release started turn to poller; lease adoption will recover it: {error}"
        ),
    }
}

pub(super) async fn may_observe(
    connection: &mut sqlx::PgConnection,
    delivery: &RunningAgentDelivery,
) -> anyhow::Result<bool> {
    let Some((input, started)) = read_intent(connection, delivery).await? else {
        return Ok(false);
    };
    let Some(input) = input else {
        return Ok(true);
    };
    let handle = owner(&input.provider, input.channel).await?;
    let actor = owner_input_actor();
    if started.is_none()
        && handle
            .v2_scheduled_rejection(&input)
            .await
            .map_err(anyhow::Error::msg)?
            .is_some()
    {
        #[cfg(any(test, feature = "test-support"))]
        let test = REJECTION_TEST.try_with(Clone::clone).ok();
        #[cfg(any(test, feature = "test-support"))]
        let pool = match &test {
            Some((pool, _)) => pool.clone(),
            None => runtime_pool(&input).await.map_err(anyhow::Error::msg)?,
        };
        #[cfg(not(any(test, feature = "test-support")))]
        let pool = runtime_pool(&input).await.map_err(anyhow::Error::msg)?;
        let delivery = delivery.clone();
        // The poller's transaction already holds this row; close after it releases its locks.
        tokio::spawn(async move {
            let result = close_start_rejected(&pool, &delivery, &handle).await;
            #[cfg(any(test, feature = "test-support"))]
            if let Some((_, done)) = test {
                let _ = done.send(matches!(&result, Ok(true)));
            }
            if let Err(error) = result {
                tracing::warn!(delivery_id=%delivery.delivery_id,%error,"owner rejection terminal close remains owed");
            }
        });
        return Ok(false);
    }
    // The observer connects to the owner's exact attempt first; a failed projection is
    // repaired under the same ticket on the next poll.
    if let Some(exact) = actor
        .unbound_attempt(&input, &handle)
        .await
        .map_err(anyhow::Error::msg)?
    {
        bind_observer(connection, delivery, &handle, &exact.attempt, exact.turn).await?;
        return Ok(false);
    }
    let bound = actor
        .may_observe(&input, &handle, started.is_none())
        .await
        .map_err(anyhow::Error::msg)?;
    Ok(bound && started.is_some_and(|started| delivery.started_at >= started))
}

async fn read_intent(
    connection: &mut sqlx::PgConnection,
    delivery: &RunningAgentDelivery,
) -> anyhow::Result<Option<(Option<OwnerInput>, Option<DateTime<Utc>>)>> {
    let row = sqlx::query_as::<_, (Option<String>, Option<DateTime<Utc>>)>(
        "SELECT error,turn_started_at FROM scheduled_message_deliveries
         WHERE id=$1 AND claim_token=$2 AND turn_id=$3 AND status='running'",
    )
    .bind(&delivery.delivery_id)
    .bind(&delivery.claim_token)
    .bind(&delivery.turn_id)
    .fetch_optional(connection)
    .await?;
    let Some((error, started)) = row else {
        return Ok(None);
    };
    let input = error
        .as_deref()
        .and_then(|error| error.strip_prefix("owner-input:"))
        .map(|raw| OwnerInput::restore(serde_json::from_str(raw)?))
        .transpose()?;
    if input.as_ref().is_some_and(|input| {
        input.context["scheduled_message_id"] != delivery.scheduled_message_id
            || input.context["delivery_id"] != delivery.delivery_id
            || input.context["turn_id"].as_str() != delivery.turn_id.as_deref()
    }) {
        anyhow::bail!("scheduled owner delivery/turn mismatch");
    }
    Ok(Some((input, started)))
}

/// The owner an intent names: a test's injected mailbox, else the live runtime's.
async fn owner(provider: &str, channel: u64) -> anyhow::Result<ChannelMailboxHandle> {
    #[cfg(any(test, feature = "test-support"))]
    if let Ok(handle) = OWNER.try_with(Clone::clone) {
        return Ok(handle);
    }
    let registry = published_runtime_registry()
        .ok_or_else(|| anyhow::anyhow!("scheduled owner unavailable"))?;
    registry
        .owner_mailbox(provider, channel)
        .await
        .map_err(anyhow::Error::msg)
}

async fn runtime_pool(input: &OwnerInput) -> Result<PgPool, String> {
    let registry = published_runtime_registry().ok_or("owner registry unavailable")?;
    registry
        .owner_runtime_pool(&input.provider, input.channel)
        .await
}

#[cfg(any(test, feature = "test-support"))]
tokio::task_local! { pub static OWNER: ChannelMailboxHandle; }

/// The owner's start of a scheduled turn after the launch fence, keeping its metadata, hint and
/// label; `None` leaves an unowned channel to the legacy start.
pub(super) async fn owned(
    pool: &PgPool,
    fire: &ClaimedFire,
    (turn_id, channel, prompt): (&str, u64, &str),
    (provider, metadata, (hint, label)): (
        &crate::services::provider::ProviderKind,
        Option<&serde_json::Value>,
        (Option<&str>, Option<&str>),
    ),
) -> anyhow::Result<Option<AgentTurnStartDisposition>> {
    let Ok(handle) = owner(provider.as_str(), channel).await else {
        return Ok(None);
    };
    let owned = owner_input_actor()
        .owned_start(
            &handle,
            provider.as_str(),
            false,
            (turn_id, channel, prompt),
        )
        .await;
    let Some((original, namespace)) = owned.map_err(anyhow::Error::msg)? else {
        return Ok(None);
    };
    let mut context = metadata.cloned().unwrap_or_else(|| serde_json::json!({}));
    context["provider"] = serde_json::json!(provider.as_str());
    context["delivery_id"] = serde_json::json!(fire.delivery_id);
    context["origin"] = serde_json::json!("scheduled");
    // What the legacy start below would be given, so the owner's start resolves the same way.
    context["metadata"] = serde_json::json!(metadata);
    context["channel_name_hint"] = serde_json::json!(hint);
    context["synthetic_label"] = serde_json::json!(label);
    (context["source"], context["is_dm"]) = (serde_json::json!(super::OUTBOX_SOURCE), false.into());
    let started = start_owned(pool, fire, &handle, turn_id, (original, namespace, context));
    let started = started.await?;
    // The owner runs an accepted start once its drive looks at the queue.
    if let (AgentTurnStartDisposition::Accepted, Some(registry)) =
        (&started, published_runtime_registry())
    {
        registry.wake_owner(provider.as_str(), channel).await;
    }
    Ok(Some(started))
}

pub(super) async fn start_owned(
    pool: &PgPool,
    fire: &ClaimedFire,
    handle: &ChannelMailboxHandle,
    turn_id: &str,
    (original, namespace, context): (
        crate::services::turn_orchestrator::PendingQueueItem,
        String,
        serde_json::Value,
    ),
) -> anyhow::Result<AgentTurnStartDisposition> {
    let provider = context["provider"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing scheduled provider"))?;
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT error FROM scheduled_message_deliveries WHERE id=$1 AND claim_token=$2",
    )
    .bind(&fire.delivery_id)
    .bind(&fire.claim_token)
    .fetch_one(pool)
    .await?;
    let input = if let Some(raw) = stored
        .as_deref()
        .and_then(|s| s.strip_prefix("owner-input:"))
    {
        serde_json::from_str(raw)?
    } else {
        OwnerInput::new(&original, &namespace, provider, context.clone())
    };
    let encoded = format!("owner-input:{}", serde_json::to_string(&input)?);
    let mut committed_input = input.clone();
    committed_input.admission_committed = Some(true);
    let committed = format!("owner-input:{}", serde_json::to_string(&committed_input)?);
    let updated=sqlx::query("UPDATE scheduled_message_deliveries SET error=$4,updated_at=NOW() WHERE id=$1 AND claim_token=$2 AND turn_id=$3 AND status='running' AND launch_committed_at IS NOT NULL")
        .bind(&fire.delivery_id).bind(&fire.claim_token).bind(turn_id).bind(&encoded).execute(pool).await?;
    if updated.rows_affected() != 1 {
        anyhow::bail!("scheduled owner intent lost claim fence");
    }
    let disposition = match owner_input_actor().confirm_admission(&input, handle).await {
        Ok(true) => AgentTurnStartDisposition::Accepted,
        Ok(false) => AgentTurnStartDisposition::Pending,
        Err(reason) => {
            tracing::warn!(%reason,"scheduled owner intent held");
            AgentTurnStartDisposition::Pending
        }
    };
    if matches!(disposition, AgentTurnStartDisposition::Accepted) {
        let projected = sqlx::query(
            "UPDATE scheduled_message_deliveries SET error=$5,updated_at=NOW()
            WHERE id=$1 AND claim_token=$2 AND turn_id=$3 AND status='running' AND error=$4",
        )
        .bind(&fire.delivery_id)
        .bind(&fire.claim_token)
        .bind(turn_id)
        .bind(&encoded)
        .bind(committed)
        .execute(pool)
        .await;
        match projected {
            Ok(result) if result.rows_affected() == 1 => {}
            Ok(_) => tracing::warn!(
                delivery_id = fire.delivery_id,
                "scheduled admission projection lost its fence; existing owner intent retained"
            ),
            Err(error) => {
                tracing::warn!(delivery_id=fire.delivery_id,%error,"scheduled admission committed; projection will retain its original ticket")
            }
        }
    }
    release_to_poller(pool, fire, turn_id).await;
    Ok(disposition)
}

pub(super) async fn bind_observer(
    connection: &mut sqlx::PgConnection,
    delivery: &RunningAgentDelivery,
    handle: &ChannelMailboxHandle,
    attempt: &str,
    source: Option<serde_json::Value>,
) -> anyhow::Result<bool> {
    let mut tx = sqlx::Connection::begin(connection).await?;
    if !db::lock_active_delivery_tx(
        &mut tx,
        &delivery.scheduled_message_id,
        &delivery.delivery_id,
        &delivery.claim_token,
    )
    .await?
    {
        return Ok(false);
    }
    let error:String=sqlx::query_scalar("SELECT error FROM scheduled_message_deliveries WHERE id=$1 AND claim_token=$2 AND turn_id=$3 AND status='running'")
        .bind(&delivery.delivery_id).bind(&delivery.claim_token).bind(&delivery.turn_id).fetch_one(&mut *tx).await?;
    let raw = error
        .strip_prefix("owner-input:")
        .ok_or_else(|| anyhow::anyhow!("owner intent missing"))?;
    let mut input = OwnerInput::restore(serde_json::from_str(raw)?)?;
    let turn_id = delivery
        .turn_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("logical turn missing"))?;
    if input.context["delivery_id"] != delivery.delivery_id {
        anyhow::bail!("stale scheduled observer");
    }
    owner_input_actor()
        .bind_observer(&mut input, handle, attempt, source, turn_id)
        .await
        .map_err(anyhow::Error::msg)?;
    let encoded = format!("owner-input:{}", serde_json::to_string(&input)?);
    let updated=sqlx::query("UPDATE scheduled_message_deliveries SET error=$4,turn_started_at=COALESCE(turn_started_at,NOW()),
            started_at=CASE WHEN turn_started_at IS NULL THEN NOW() ELSE started_at END,
            lease_expires_at=NOW()+($5::bigint*INTERVAL '1 second'),updated_at=NOW()
            WHERE id=$1 AND claim_token=$2 AND turn_id=$3 AND status='running' AND launch_committed_at IS NOT NULL")
        .bind(&delivery.delivery_id).bind(&delivery.claim_token).bind(turn_id).bind(encoded).bind(LEASE_SECS).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(updated.rows_affected() == 1)
}

pub(super) async fn close_start_rejected(
    pool: &PgPool,
    delivery: &RunningAgentDelivery,
    handle: &ChannelMailboxHandle,
) -> anyhow::Result<bool> {
    let mut tx = pool.begin().await?;
    if !db::lock_active_delivery_tx(
        &mut tx,
        &delivery.scheduled_message_id,
        &delivery.delivery_id,
        &delivery.claim_token,
    )
    .await?
    {
        return Ok(false);
    }
    let Some((Some(input), None)) = read_intent(&mut tx, delivery).await? else {
        return Ok(false);
    };
    let Some(reason) = handle
        .v2_scheduled_rejection(&input)
        .await
        .map_err(anyhow::Error::msg)?
    else {
        return Ok(false);
    };
    let (next, forced) = compute_resume(
        delivery.schedule.as_deref(),
        &delivery.timezone,
        delivery.scheduled_at,
        delivery.expires_at,
        Utc::now(),
    );
    let terminal = forced.unwrap_or(db::STATUS_FAILED);
    let next = forced.is_none().then_some(next).flatten();
    let transitioned = db::finish_locked_delivery_and_finalize_parent_tx(
        &mut tx,
        &delivery.delivery_id,
        &delivery.claim_token,
        db::DELIVERY_FAILED,
        Some(&reason),
        None,
        None,
        &delivery.scheduled_message_id,
        false,
        terminal,
        next,
    )
    .await?;
    tx.commit().await?;
    Ok(transitioned)
}

#[cfg(any(test, feature = "test-support"))]
tokio::task_local! { pub static REJECTION_TEST: (PgPool,tokio::sync::mpsc::UnboundedSender<bool>); }

#[cfg(any(test, feature = "test-support"))]
pub mod test_access {
    pub use super::disposition::AgentTurnStartDisposition;
    #[cfg(unix)]
    use super::{ChannelMailboxHandle, ClaimedFire, PgPool, RunningAgentDelivery};
    #[cfg(unix)]
    pub use super::{OWNER, REJECTION_TEST};
    #[cfg(unix)]
    use crate::services::turn_orchestrator::PendingQueueItem;

    #[cfg(unix)]
    pub async fn start_owned(
        pool: &PgPool,
        fire: &ClaimedFire,
        handle: &ChannelMailboxHandle,
        turn_id: &str,
        input: (PendingQueueItem, String, serde_json::Value),
    ) -> anyhow::Result<AgentTurnStartDisposition> {
        super::start_owned(pool, fire, handle, turn_id, input).await
    }

    #[cfg(unix)]
    pub async fn bind_observer(
        connection: &mut sqlx::PgConnection,
        delivery: &RunningAgentDelivery,
        handle: &ChannelMailboxHandle,
        attempt: &str,
        source: Option<serde_json::Value>,
    ) -> anyhow::Result<bool> {
        super::bind_observer(connection, delivery, handle, attempt, source).await
    }

    #[cfg(unix)]
    pub async fn close_start_rejected(
        pool: &PgPool,
        delivery: &RunningAgentDelivery,
        handle: &ChannelMailboxHandle,
    ) -> anyhow::Result<bool> {
        super::close_start_rejected(pool, delivery, handle).await
    }
}
