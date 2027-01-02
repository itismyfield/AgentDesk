use super::*;
use crate::domain::message_split::{DISCORD_MSG_LIMIT, inline_parts, split_message_with_limit};

pub(super) fn needs_reconciliation(
    event: &TaskCardEvent,
    clients: &CardDeliveryClients,
    claimed: &ClaimedCard,
) -> bool {
    if !claimed.post_started || event.payload.is_completion_card() {
        return false;
    }
    let desired = clients.for_event(event);
    desired.is_none_or(|bot| bot.key != claimed.bot_key)
        || !super::super::session_notice::is_inline(&claimed.rendered_content)
}

pub(super) async fn reconcile_legacy<T: TaskCardTransport>(
    pool: &PgPool,
    clients: &CardDeliveryClients,
    transport: &T,
    claimed: &ClaimedCard,
) -> Result<CardEnsureOutcome, CardEnsureError> {
    let Some(bot) = clients.by_key(&claimed.bot_key) else {
        let error = "legacy task POST bot unavailable; preserved without fallback";
        store::mark_failure(pool, claimed, error)
            .await
            .map_err(CardEnsureError::Store)?;
        return Err(CardEnsureError::Transient(error.to_string()));
    };
    let attempt = store::begin_card_post(pool, claimed)
        .await
        .map_err(CardEnsureError::Store)?;
    let hash = content_hash(&claimed.rendered_content);
    match transport
        .reconcile_card_post(
            bot,
            claimed.scope.channel_id,
            &claimed.discord_nonce,
            &hash,
            attempt.started_at,
        )
        .await
    {
        CardPostReconcile::Found(message_id) => {
            store::mark_posted(pool, claimed, message_id, &claimed.rendered_content, &hash)
                .await
                .map_err(CardEnsureError::Store)?;
            Ok(CardEnsureOutcome {
                message_id,
                bot_key: claimed.bot_key.clone(),
                disposition: CardDisposition::Existing,
            })
        }
        CardPostReconcile::Missing(error)
        | CardPostReconcile::Ambiguous(error)
        | CardPostReconcile::Transient(error)
        | CardPostReconcile::Permanent(error) => {
            store::mark_failure(pool, claimed, &error)
                .await
                .map_err(CardEnsureError::Store)?;
            Err(CardEnsureError::Ambiguous(format!(
                "legacy task POST requires its original receipt: {error}"
            )))
        }
    }
}
pub(super) async fn deliver_claim<T: TaskCardTransport>(
    pool: &PgPool,
    clients: &CardDeliveryClients,
    transport: &T,
    event: &TaskCardEvent,
    claimed: ClaimedCard,
) -> Result<CardEnsureOutcome, CardEnsureError> {
    if matches!(claimed.action, store::ClaimAction::Post)
        && inline_delivery::needs_reconciliation(event, clients, &claimed)
    {
        return inline_delivery::reconcile_legacy(pool, clients, transport, &claimed).await;
    }
    let content = match claimed.action {
        store::ClaimAction::Post if !claimed.rendered_content.is_empty() => {
            claimed.rendered_content.clone()
        }
        _ => event.payload.render(claimed.update_count),
    };
    let status = event.payload.card_status();
    let split = |text: &str| match transport.message_limit() {
        DISCORD_MSG_LIMIT => inline_parts(text),
        limit => split_message_with_limit(text, limit),
    };
    let parts = split(&content);
    let old_len = match claimed.action {
        store::ClaimAction::Edit { .. } => split(&claimed.rendered_content).len(),
        store::ClaimAction::Post => 0,
    };
    let (claimed, outcome) = send_part(
        pool, clients, transport, claimed, &parts[0], &content, status,
    )
    .await?;
    let part_scope = |index: usize| {
        let mut scope = claimed.scope.clone();
        scope.event_key = full_fingerprint(&[
            "card-part",
            &scope.event_key,
            scope
                .terminal_delivery_fingerprint
                .as_deref()
                .unwrap_or_default(),
            &index.to_string(),
        ]);
        scope.terminal_delivery_fingerprint = None;
        scope
    };
    let sync = async {
        for (index, part) in parts.iter().enumerate().skip(1) {
            let scope = part_scope(index);
            let claim =
                store::claim_card_pg(pool, &scope, &claimed.bot_key, part, &content_hash(part))
                    .await
                    .map_err(CardEnsureError::Store)?;
            match claim {
                CardClaim::Owned(child) => {
                    let (child, posted) =
                        send_part(pool, clients, transport, *child, part, part, status).await?;
                    commit_part(pool, &child, posted.message_id, part).await?;
                }
                CardClaim::Existing { .. } => {}
                CardClaim::Busy { bot_key } => return Err(CardEnsureError::Busy(bot_key)),
            }
        }
        for index in parts.len()..old_len {
            let scope = part_scope(index);
            if let Some((key, id)) = store::posted_part(pool, &scope)
                .await
                .map_err(CardEnsureError::Store)?
            {
                let bot = clients.by_key(&key).ok_or_else(|| {
                    CardEnsureError::Transient(format!("missing task card bot {key}"))
                })?;
                transport
                    .delete_card(bot, scope.channel_id, id)
                    .await
                    .map_err(map_transport_error)?;
            }
        }
        Ok::<_, CardEnsureError>(())
    }
    .await;
    if let Err(error) = sync {
        store::mark_failure(pool, &claimed, &error.to_string())
            .await
            .map_err(CardEnsureError::Store)?;
        return Err(error);
    }
    commit_part(pool, &claimed, outcome.message_id, &content).await?;
    Ok(outcome)
}

async fn commit_part(
    pool: &PgPool,
    claimed: &ClaimedCard,
    id: u64,
    content: &str,
) -> Result<(), CardEnsureError> {
    let hash = content_hash(content);
    match claimed.action {
        store::ClaimAction::Post => store::mark_posted(pool, claimed, id, content, &hash).await,
        store::ClaimAction::Edit { .. } => {
            store::mark_edited(pool, claimed, id, content, &hash).await
        }
    }
    .map_err(CardEnsureError::Store)
}

async fn send_part<T: TaskCardTransport>(
    pool: &PgPool,
    clients: &CardDeliveryClients,
    transport: &T,
    mut claimed: ClaimedCard,
    wire: &str,
    content: &str,
    status: Option<&'static str>,
) -> Result<(ClaimedCard, CardEnsureOutcome), CardEnsureError> {
    let Some(bot) = clients.by_key(&claimed.bot_key) else {
        let error = format!("the card's pinned bot {} is unavailable", claimed.bot_key);
        store::mark_failure(pool, &claimed, &error)
            .await
            .map_err(CardEnsureError::Store)?;
        return Err(CardEnsureError::Permanent(error));
    };
    if let store::ClaimAction::Edit { message_id } = claimed.action {
        match transport
            .edit_card(bot, claimed.scope.channel_id, message_id, wire, status)
            .await
        {
            Ok(()) => {
                let outcome = CardEnsureOutcome {
                    message_id,
                    bot_key: claimed.bot_key.clone(),
                    disposition: CardDisposition::Edited,
                };
                return Ok((claimed, outcome));
            }
            Err(TaskCardTransportError::ConfirmedMissing(_)) => {
                claimed = store::prepare_replacement(
                    pool,
                    &claimed,
                    message_id,
                    content,
                    &content_hash(content),
                )
                .await
                .map_err(CardEnsureError::Store)?;
            }
            Err(error) => {
                store::mark_failure(pool, &claimed, &error.to_string())
                    .await
                    .map_err(CardEnsureError::Store)?;
                return Err(map_transport_error(error));
            }
        }
    }
    let message_id = deliver_card_post_claim(
        pool,
        transport,
        bot,
        &claimed,
        wire,
        &content_hash(wire),
        status,
    )
    .await?;
    let outcome = CardEnsureOutcome {
        message_id,
        bot_key: claimed.bot_key.clone(),
        disposition: if claimed.revision > 1 && !claimed.new_terminal_completion {
            CardDisposition::Replaced
        } else {
            CardDisposition::Created
        },
    };
    Ok((claimed, outcome))
}
