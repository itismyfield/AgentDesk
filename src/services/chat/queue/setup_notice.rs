use crate::db::message_outbox::setup_notice::POST as SETUP;
use crate::services::message_outbox::OutboxMessage;
use crate::services::turn_orchestrator::ChannelMailboxHandle;
use sha2::{Digest, Sha256};

pub const SOURCE: &str = "retained_input_notice";

pub(super) fn setup_key(namespace: &str, message: u64) -> String {
    let namespace = Sha256::digest(namespace.as_bytes());
    format!("retained-setup:{namespace:x}:{message}")
}

async fn clear_row(
    pool: &sqlx::PgPool,
    provider: &str,
    channel: u64,
    namespace: &str,
    message: u64,
) -> Result<(), String> {
    use crate::services::message_outbox::{
        clear_setup_notice, enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx,
    };
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let id = enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx(
        &mut tx,
        OutboxMessage {
            target: &format!("channel:{channel}"),
            content: "",
            bot: provider,
            source: SOURCE,
            reason_code: Some(SETUP),
            session_key: Some(&setup_key(namespace, message)),
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    clear_setup_notice(&mut tx, id)
        .await
        .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())
}

pub(in crate::services::chat) async fn clear_setup(
    pool: &sqlx::PgPool,
    handle: &ChannelMailboxHandle,
    provider: &str,
    channel: u64,
) -> Result<(), String> {
    let (namespace, messages) = handle
        .v2_request(|slot| {
            let owner = slot.as_ref().ok_or("no input owner")?;
            Ok((
                owner
                    .snapshot
                    .namespace
                    .clone()
                    .ok_or("missing namespace")?,
                owner.delivered_setup_notices(),
            ))
        })
        .await?;
    for message in messages {
        clear_row(pool, provider, channel, &namespace, message).await?;
        let cleared_namespace = namespace.clone();
        handle
            .v2_request(move |slot| match slot.as_mut() {
                Some(owner)
                    if owner.snapshot.namespace.as_deref() == Some(cleared_namespace.as_str()) =>
                {
                    owner.setup_notice_cleared(message)
                }
                _ => Ok(()),
            })
            .await?;
    }
    Ok(())
}

pub(in crate::services::chat) fn clear_setup_later(
    pool: &sqlx::PgPool,
    handle: &ChannelMailboxHandle,
    provider: &str,
    channel: u64,
) {
    let (pool, handle, provider) = (pool.clone(), handle.clone(), provider.to_owned());
    tokio::spawn(async move {
        if let Err(error) = clear_setup(&pool, &handle, &provider, channel).await {
            tracing::warn!(channel_id=channel,%error,"held notice cleanup remains owed");
        }
    });
}
