use sqlx::PgPool;

use super::PendingMessageOutboxRow;
use crate::services::cluster::intake_router_hook::owner_record::event::{self, Step};
use crate::services::discord::health::HealthRegistry;

pub(super) const UNRESOLVED: &str = "409 Conflict";

pub(super) async fn deliver(
    registry: &HealthRegistry,
    pg_pool: &PgPool,
    row: &PendingMessageOutboxRow,
) -> (String, String) {
    let event = match event::begin_post(pg_pool, row.id).await {
        Ok(Step::Post(event)) => event,
        Ok(Step::Sent(message_id)) => return sent(&message_id),
        Ok(Step::Uncertain) => {
            return (
                UNRESOLVED.into(),
                "routing notice may already be visible; not reposting".into(),
            );
        }
        Ok(Step::Unowned) => {
            return (
                UNRESOLVED.into(),
                "routing notice has no owner pointer".into(),
            );
        }
        Err(error) => return ("503 Service Unavailable".into(), error.to_string()),
    };
    let Some(channel) = event
        .target
        .strip_prefix("channel:")
        .and_then(|id| id.parse::<u64>().ok())
        .filter(|id| *id != 0)
    else {
        return (
            UNRESOLVED.into(),
            "routing notice target is not a channel".into(),
        );
    };
    let nonce = event.nonce.clone();
    let content =
        crate::domain::outbound::alert_origin::prepend_operational_alert_origin(&event.content);
    let message_id = match crate::services::discord::outbound::send_gate::post_routing_notice(
        registry, channel, &content, &event.bot, &nonce,
    )
    .await
    {
        Ok(message_id) => message_id,
        Err((status, error)) => return (status.into(), error),
    };
    match event::record_sent(pg_pool, row.id, &event.nonce, &message_id).await {
        Ok(true) => sent(&message_id),
        Ok(false) => (
            "503 Service Unavailable".into(),
            "routing notice cursor was not posting".into(),
        ),
        Err(error) => ("503 Service Unavailable".into(), error.to_string()),
    }
}

pub(in crate::server) async fn checkpoint(
    pool: &PgPool,
    row: &PendingMessageOutboxRow,
    index: usize,
    receipt: Option<&str>,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE remote_agent_delivery_batches SET
           started_at=CASE WHEN $5::text IS NULL THEN clock_timestamp() END,
           confirmed=CASE WHEN $5 IS NULL THEN confirmed ELSE array_append(confirmed,$5) END,
           confirmed_at=CASE WHEN $5 IS NULL THEN confirmed_at ELSE clock_timestamp() END
         WHERE outbox_id=$1 AND cardinality(confirmed)=$4 AND (started_at IS NULL)=($5 IS NULL)
           AND EXISTS (SELECT 1 FROM message_outbox WHERE id=$1 AND status='processing'
             AND claim_owner=$2 AND claimed_at=$3 FOR UPDATE)
         RETURNING outbox_id",
    )
    .bind(row.id)
    .bind(&row.claim_owner)
    .bind(row.claimed_at)
    .bind(index as i32)
    .bind(receipt)
    .fetch_one(pool)
    .await?;
    Ok(())
}

pub(super) async fn deliver_owned(
    registry: &HealthRegistry,
    pool: &PgPool,
    row: &PendingMessageOutboxRow,
) -> anyhow::Result<(String, String)> {
    use crate::services::discord::outbound::send_gate;
    use adk_runtime::services::remote_agent_mailbox::{Error, destination};
    use anyhow::Context;
    let refused = |reason: &str| Ok(("422 Unprocessable Entity".into(), reason.to_owned()));
    let mut owner = match destination(pool, row.id, &row.content).await {
        Ok(Some(owner)) => owner,
        Ok(None) => return refused("missing mailbox owner"),
        Err(Error::Conflict) => return refused("mailbox digest or part count mismatch"),
        Err(error) => return Err(error.into()),
    };
    if row.target != format!("channel:{}", owner.channel)
        || row.bot != owner.bot.to_string()
        || !matches!(&row.attachment, Ok(None))
    {
        return refused("mailbox destination or attachment mismatch");
    }
    if owner.publication {
        use crate::config::remote_agents::{binding, publication};
        let Some(p) = publication() else {
            return refused("publication disabled");
        };
        if (owner.channel, owner.guild, owner.bot)
            != (p.channel_id, p.guild_id, p.reply_bot_user_id)
        {
            return refused("publication destination mismatch");
        }
        let name = binding(owner.channel).and_then(|b| b.reply_bot.as_deref());
        if registry
            .reply_bot_identity(name)
            .await
            .map_err(anyhow::Error::msg)?
            != Some(owner.bot)
        {
            return refused("publication bot identity mismatch");
        }
    }
    let parts = crate::domain::message_split::mailbox_parts(&row.content);
    for (index, part) in parts.into_iter().enumerate().skip(owner.confirmed.len()) {
        let http = match send_gate::resolve_original_bot_http(
            registry,
            (owner.channel, owner.guild, owner.bot),
            owner.publication,
        )
        .await
        {
            Ok(http) => http,
            Err((status, reason)) => return Ok((status.into(), reason)),
        };
        let nonce = format!("{}{index}", owner.nonce);
        let content = crate::domain::outbound::alert_origin::mailbox_content(part, &nonce);
        let started = owner.started.take();
        if started.is_none() {
            checkpoint(pool, row, index, None).await?;
        }
        let message = match tokio::time::timeout(
            std::time::Duration::from_secs(5),
            send_gate::mailbox_receipt(http, (owner.channel, owner.bot), &content, &nonce, started),
        )
        .await?
        {
            Ok(id) => id,
            Err((status, reason)) => return Ok((status.into(), reason)),
        };
        checkpoint(pool, row, index, Some(&message)).await?;
        owner.confirmed.push(message);
    }
    Ok(sent(owner.confirmed.last().context("empty batch")?))
}

fn sent(message_id: &str) -> (String, String) {
    (
        "200 OK".into(),
        serde_json::json!({"ok": true, "message_id": message_id}).to_string(),
    )
}
