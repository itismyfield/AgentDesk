//! Registration and start of a receipt; the request start path connects these.

use super::super::receipt::ReceiptSnapshot;
use super::{WriteError, commit, refused};
use sha2::{Digest, Sha256};
use sqlx::PgPool;

/// The original request: stable key, scope, every absorbed source, original text and side inputs.
pub struct CanonicalInput {
    pub request_key: String,
    pub provider: String,
    pub channel: String,
    pub sources: Vec<String>,
    pub original_text: String,
    pub owner_id: String,
    pub agent_id: String,
    pub attachments: serde_json::Value,
    pub reply_context: Option<String>,
    /// `new_input` for a fresh request, `reentry` for a stored operation coming back.
    pub provenance: &'static str,
}

impl CanonicalInput {
    /// Hash of the original text, independent of any history added to the executed prompt.
    pub(crate) fn original_hash(&self) -> String {
        hex::encode(Sha256::digest(self.original_text.as_bytes()))
    }
}

/// Registers the request once under its key, or returns the receipt already stored under it.
/// Same-key registrations are serialised, so a later one reuses the first instead of being fenced.
pub async fn register_or_reuse(
    pool: &PgPool,
    input: &CanonicalInput,
    instance: &str,
) -> Result<ReceiptSnapshot, WriteError> {
    let mut tx = pool.begin().await.map_err(WriteError::Storage)?;
    let stored = register_or_reuse_on_tx(&mut tx, input, instance).await?;
    commit(tx).await?;
    Ok(stored)
}

/// Reuses the caller's transaction so preserving an unstarted delivery cannot commit half custody.
pub async fn register_or_reuse_on_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    input: &CanonicalInput,
    instance: &str,
) -> Result<ReceiptSnapshot, WriteError> {
    sqlx::query("SELECT pg_advisory_xact_lock(6008, hashtext($1))")
        .bind(&input.request_key)
        .execute(&mut **tx)
        .await
        .map_err(WriteError::Storage)?;
    let stored = match stored_request(tx, &input.request_key).await? {
        Some(stored) => stored,
        None => {
            insert_registered(tx, input, instance).await?;
            stored_request(tx, &input.request_key)
                .await?
                .ok_or(WriteError::CasMiss)?
        }
    };
    if !stored.names(input) {
        return Err(WriteError::IdentityConflict(stored.receipt.id));
    }
    Ok(stored.receipt)
}

/// A stored receipt with the request identity it was registered under.
#[derive(sqlx::FromRow)]
struct StoredRequest {
    #[sqlx(flatten)]
    receipt: ReceiptSnapshot,
    provider: String,
    channel_id: String,
    request_owner_id: String,
    agent_id: String,
    attachment_refs: serde_json::Value,
    reply_context: Option<String>,
}

impl StoredRequest {
    /// Same key, scope, sources, owner, agent, side inputs and original text; provenance may differ.
    fn names(&self, input: &CanonicalInput) -> bool {
        let receipt = &self.receipt;
        receipt.request_key.as_deref() == Some(input.request_key.as_str())
            && self
                .provider
                .trim()
                .eq_ignore_ascii_case(input.provider.trim())
            && self.channel_id == input.channel
            && receipt.sources == input.sources
            && self.request_owner_id == input.owner_id
            && self.agent_id == input.agent_id
            && self.attachment_refs == input.attachments
            && self.reply_context == input.reply_context
            && receipt.request_hash.as_deref() == Some(input.original_hash().as_str())
    }
}

async fn stored_request(
    conn: &mut sqlx::PgConnection,
    key: &str,
) -> Result<Option<StoredRequest>, WriteError> {
    sqlx::query_as(
        "SELECT id, replay_source_message_ids AS sources, replay_disposition AS disposition,
                replay_episode_nonce AS episode_nonce, replay_request_key AS request_key,
                replay_request_hash AS request_hash, user_text AS original_text,
                replay_preserved AS preserved, provider, channel_id, request_owner_id, agent_id,
                attachment_refs, reply_context
           FROM intake_outbox
          WHERE replay_disposition IS NOT NULL
            AND replay_request_key = $1",
    )
    .bind(key)
    .fetch_optional(conn)
    .await
    .map_err(WriteError::Storage)
}

async fn insert_registered(
    conn: &mut sqlx::PgConnection,
    input: &CanonicalInput,
    instance: &str,
) -> Result<(), WriteError> {
    sqlx::query(
        "INSERT INTO intake_outbox (
            target_instance_id, forwarded_by_instance_id, channel_id, user_msg_id,
            request_owner_id, user_text, reply_context, attachment_refs, turn_kind, agent_id,
            provider, status, replay_only, replay_disposition, replay_source_message_ids,
            replay_episode_nonce, replay_request_hash, replay_request_key, replay_preserved)
         VALUES ($1, $1, $2, ($3::TEXT[])[cardinality($3::TEXT[])], $4, $5, $6, $7, 'foreground',
                 $8, $9, 'unknown', TRUE, 'registered_not_started', $3, $10, $11, $12,
                 jsonb_build_object('provenance', $13::TEXT))
         ON CONFLICT (replay_request_key) WHERE replay_request_key IS NOT NULL DO NOTHING",
    )
    .bind(instance)
    .bind(&input.channel)
    .bind(&input.sources)
    .bind(&input.owner_id)
    .bind(&input.original_text)
    .bind(&input.reply_context)
    .bind(&input.attachments)
    .bind(&input.agent_id)
    .bind(&input.provider)
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(input.original_hash())
    .bind(&input.request_key)
    .bind(input.provenance)
    .execute(conn)
    .await
    .map_err(refused)?;
    Ok(())
}
