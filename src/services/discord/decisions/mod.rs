pub(crate) mod discussion;
pub(crate) mod followup;
pub(crate) use adk_discord::services::discord::decisions::images;
pub(crate) mod ingress;
pub(crate) mod project;
pub(crate) mod publication;
use adk_discord::services::discord::decisions::recommendation;
pub(crate) use adk_discord::services::discord::decisions::requester;
pub(crate) use adk_discord::services::discord::decisions::runtime;
mod work_result;
pub(crate) mod worker;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::db::campaigns::{stale::blocked_until, validate_id};
use crate::db::decisions::requests::{self, CampaignWait, NewRequest, Publication, Stored};
use crate::domain::decision_options::{self, AskOption, OptionRow};

#[derive(Debug, Deserialize)]
pub(crate) struct Target {
    pub channel_id: String,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct Ask {
    pub agent_id: String,
    #[serde(default)]
    pub target: Option<Target>,
    #[serde(default)]
    pub record_only: bool,
    #[serde(default)]
    multiple: bool,
    #[serde(default)]
    pub provider_hint: Option<String>,
    #[serde(default)]
    recipient: Option<String>,
    #[serde(rename = "ref")]
    request_ref: String,
    #[serde(default)]
    idempotency_key: Option<String>,
    title: String,
    #[serde(default)]
    context: String,
    #[serde(default = "images::empty")]
    images: serde_json::Value,
    options: Vec<AskOption>,
    #[serde(default)]
    campaign_wait: Option<serde_json::Value>,
    #[serde(skip)]
    stage_run_id: Option<Uuid>,
}

impl Ask {
    pub(crate) fn recipient(&self) -> Option<&str> {
        let recipient = self.recipient.as_deref().map(str::trim);
        recipient.filter(|id| !id.is_empty())
    }

    fn fits(&self) -> bool {
        let texts = [
            self.title.as_str(),
            &self.context,
            &self.agent_id,
            &self.request_ref,
        ];
        decision_options::fits(texts, &self.options)
    }

    fn stored_options(&self) -> Result<Vec<OptionRow>, &'static str> {
        if self.request_ref.trim().is_empty() || self.title.trim().is_empty() {
            return Err("ref_and_title_required");
        }
        decision_options::stored_options(&self.options, self.multiple)
    }

    fn bound_wait(&self, options: &[OptionRow]) -> Result<Option<CampaignWait>, &'static str> {
        let Some(asked) = &self.campaign_wait else {
            return Ok(None);
        };
        CampaignWait::deserialize(asked)
            .ok()
            .filter(|_| self.recipient().is_none() && !self.multiple)
            .filter(|wait| {
                validate_id(&wait.campaign_id).is_ok()
                    && validate_id(&wait.node_id).is_ok()
                    && wait.head_sha.len() == 40
                    && wait.head_sha.bytes().all(|b| b.is_ascii_hexdigit())
                    && (options.iter()).any(|o| o.key.as_deref() == Some(wait.approve.as_str()))
            })
            .map(|mut wait| {
                wait.head_sha.make_ascii_lowercase();
                Some(wait)
            })
            .ok_or("campaign_wait_invalid")
    }
}

#[derive(Debug)]
pub(crate) enum AskError {
    Invalid(&'static str),
    Conflict,
    Storage(sqlx::Error),
}

pub(crate) async fn store(
    pool: &PgPool,
    ask: &Ask,
    scope: (u64, u64),
    capability_sha256: &str,
) -> Result<(Uuid, bool, Publication), AskError> {
    let mut tx = pool.begin().await.map_err(AskError::Storage)?;
    let stored = store_on(&mut tx, ask, scope, capability_sha256).await?;
    tx.commit().await.map_err(AskError::Storage)?;
    if stored.1 && !ask.multiple {
        recommendation::fill(pool, stored.0, (&ask.title, &ask.context), &ask.options).await;
    }
    Ok(stored)
}

async fn store_on(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ask: &Ask,
    (logical_channel_id, target_channel_id): (u64, u64),
    capability_sha256: &str,
) -> Result<(Uuid, bool, Publication), AskError> {
    let options = ask.stored_options().map_err(AskError::Invalid)?;
    let campaign_wait = ask.bound_wait(&options).map_err(AskError::Invalid)?;
    if !ask.fits() {
        return Err(AskError::Invalid("decision_post_too_long"));
    }
    let (request_ref, title) = (ask.request_ref.trim(), ask.title.trim());
    let key = (ask.idempotency_key.as_deref().map(str::trim))
        .filter(|key| !key.is_empty())
        .unwrap_or(request_ref);
    let mut payload = serde_json::json!([
        ask.agent_id,
        target_channel_id,
        request_ref,
        title,
        ask.context,
        options
    ]);
    if let (true, Some(items)) = (ask.record_only, payload.as_array_mut()) {
        items.push(true.into());
    }
    let (images, uploads) = images::validate(&ask.images, &options)
        .await
        .ok_or(AskError::Invalid(images::RULE))?;
    if !images.is_empty() {
        payload.as_array_mut().unwrap().push(ask.images.clone());
    }
    if let (Some(wait), Some(items)) = (&campaign_wait, payload.as_array_mut()) {
        items.push(serde_json::json!(wait));
    }
    if let (Some(id), Some(items)) = (ask.recipient(), payload.as_array_mut()) {
        items.push(serde_json::json!({ "recipient": id }));
    }
    if let (true, Some(items)) = (ask.multiple, payload.as_array_mut()) {
        items.push(serde_json::json!({ "multiple": true }));
    }
    let payload_sha256 = hex::encode(Sha256::digest(payload.to_string().as_bytes()));
    let expires_at = match &campaign_wait {
        Some(wait) => blocked_until(tx, &serde_json::json!(wait))
            .await
            .map_err(AskError::Storage)?,
        None => None,
    };
    let new = NewRequest {
        agent_id: &ask.agent_id,
        logical_channel_id,
        target_channel_id,
        request_ref,
        idempotency_key: key,
        payload_sha256: &payload_sha256,
        capability_sha256,
        title,
        context: &ask.context,
        images: &images,
        uploads: &uploads,
        options: &options,
        multiple: ask.multiple,
        record_only: ask.record_only,
        expires_at,
        campaign_wait: campaign_wait.as_ref(),
        recipient: ask.recipient(),
        stage_run_id: ask.stage_run_id,
    };
    match requests::store_once(tx, &new).await {
        Ok(Stored::Created(id)) => Ok((id, true, Publication::default())),
        Ok(Stored::Same(id, publication)) => Ok((id, false, publication)),
        Ok(Stored::Conflict) => Err(AskError::Conflict),
        Err(error) => Err(AskError::Storage(error)),
    }
}

#[cfg(test)]
#[path = "ask_tests.rs"]
mod tests;
