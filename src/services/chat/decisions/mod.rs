#[path = "../../discord/decisions/discussion.rs"]
pub mod discussion;
#[path = "../../discord/decisions/followup.rs"]
pub mod followup;
pub mod images;
#[path = "../../discord/decisions/ingress.rs"]
pub mod ingress;
pub mod project;
#[path = "../../discord/decisions/publication.rs"]
pub mod publication;
pub mod recommendation;
pub mod requester;
pub mod runtime;
pub mod work_result;
#[path = "../../discord/decisions/worker.rs"]
pub mod worker;

use recommendation::Scores;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::db::campaigns::{stale::blocked_until, validate_id};
use crate::db::decisions::requests::{self, CampaignWait, NewRequest, Publication, Scope, Stored};
use crate::domain::decision_options::{self, AskOption, OptionRow};

#[derive(Debug, Deserialize)]
pub struct Target {
    pub channel_id: String,
}

pub use crate::domain::decision_options::Recipient;

#[derive(Debug, Default, Deserialize)]
pub struct Ask {
    pub agent_id: String,
    pub target: Option<Target>,
    #[serde(default)]
    pub record_only: bool,
    #[serde(default)]
    pub blocking: bool,
    #[serde(default)]
    pub multiple: bool,
    pub provider_hint: Option<String>,
    pub recipient: Option<Recipient>,
    #[serde(rename = "ref")]
    pub request_ref: String,
    pub idempotency_key: Option<String>,
    pub title: String,
    #[serde(default)]
    pub context: String,
    #[serde(default = "images::empty")]
    pub images: Value,
    pub options: Vec<AskOption>,
    campaign_wait: Option<Value>,
    #[serde(skip)]
    stage_run_id: Option<Uuid>,
    #[serde(skip)]
    image_notice: String,
}

impl Ask {
    fn key(&self) -> &str {
        self.idempotency_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .unwrap_or(self.request_ref.trim())
    }

    fn validate(&self) -> Result<(Vec<OptionRow>, Option<CampaignWait>), AskError> {
        let options = self.stored_options().map_err(AskError::Invalid)?;
        let campaign_wait = self.bound_wait(&options).map_err(AskError::Invalid)?;
        if !self.fits() {
            return Err(AskError::Invalid("decision_post_too_long"));
        }
        Ok((options, campaign_wait))
    }

    pub fn recipient(&self) -> Option<&str> {
        Some(self.recipient.as_ref()?.specified()?.value())
    }

    pub fn fits(&self) -> bool {
        let texts = [
            self.title.as_str(),
            &self.context,
            &self.agent_id,
            &self.request_ref,
        ];
        decision_options::fits(texts, &self.options)
    }

    pub fn stored_options(&self) -> Result<Vec<OptionRow>, &'static str> {
        if self.request_ref.trim().is_empty() || self.title.trim().is_empty() {
            return Err("ref_and_title_required");
        }
        decision_options::stored_options(&self.options, self.multiple)
    }

    pub fn bound_wait(&self, options: &[OptionRow]) -> Result<Option<CampaignWait>, &'static str> {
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
pub enum AskError {
    Invalid(&'static str),
    Unclear(&'static str, &'static str),
    Conflict,
    Storage(sqlx::Error),
}

async fn review(pool: &PgPool, ask: &Ask, channel: u64) -> Result<Scores, AskError> {
    let (options, _) = ask.validate()?;
    let exists = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM decision_requests WHERE requester_agent_id=$1 AND logical_channel_id=$2 AND idempotency_key=$3)",
    );
    let existing = exists
        .bind(&ask.agent_id)
        .bind(channel.to_string())
        .bind(ask.key());
    if existing.fetch_one(pool).await.map_err(AskError::Storage)? {
        return Ok(Scores::Skip);
    }
    recommendation::review(ask.title.trim(), &ask.context, &options, ask.multiple)
        .await
        .map_err(|(code, message)| AskError::Unclear(code, message))
}

pub async fn store(
    pool: &PgPool,
    ask: &Ask,
    scope: (u64, u64),
    capability_sha256: &str,
) -> Result<(Uuid, bool, Publication), AskError> {
    let scores = review(pool, ask, scope.0).await?;
    let mut tx = pool.begin().await.map_err(AskError::Storage)?;
    let stored = store_on(&mut tx, ask, scope, capability_sha256).await?;
    tx.commit().await.map_err(AskError::Storage)?;
    if stored.1 {
        recommendation::fill(pool, stored.0, scores).await;
    }
    Ok(stored)
}

async fn store_on(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ask: &Ask,
    (logical_channel_id, target_channel_id): (u64, u64),
    capability_sha256: &str,
) -> Result<(Uuid, bool, Publication), AskError> {
    let (options, campaign_wait) = ask.validate()?;
    let (request_ref, title) = (ask.request_ref.trim(), ask.title.trim());
    let (images, uploads) = images::validate(&ask.images, &options)
        .await
        .ok_or(AskError::Invalid(images::RULE))?;
    let mut items = vec![
        json!(ask.agent_id),
        target_channel_id.into(),
        request_ref.into(),
        title.into(),
        json!(ask.context),
        json!(options),
    ];
    items.extend(ask.record_only.then_some(Value::Bool(true)));
    items.extend((!images.is_empty()).then(|| ask.images.clone()));
    items.extend(campaign_wait.as_ref().map(|wait| json!(wait)));
    items.extend(ask.recipient().map(|id| json!({ "recipient": id })));
    let direct = matches!(ask.recipient, Some(Recipient::Direct { .. }));
    items.extend(direct.then(|| json!({"dm_only": true})));
    items.extend(ask.multiple.then(|| json!({ "multiple": true })));
    items.extend(ask.blocking.then(|| json!({"blocking": true})));
    let payload_sha256 = hex::encode(Sha256::digest(Value::Array(items).to_string()));
    let expires_at = match &campaign_wait {
        Some(wait) => blocked_until(tx, &json!(wait))
            .await
            .map_err(AskError::Storage)?,
        None => None,
    };
    let mut context = std::borrow::Cow::Borrowed(ask.context.as_str());
    if !ask.image_notice.is_empty() {
        context = format!("{context}\n{}", ask.image_notice).into();
    }
    let new = NewRequest {
        agent_id: &ask.agent_id,
        logical_channel_id,
        target_channel_id,
        request_ref,
        idempotency_key: ask.key(),
        payload_sha256: &payload_sha256,
        capability_sha256,
        title,
        context: &context,
        images: &images,
        uploads: &uploads,
        options: &options,
        multiple: ask.multiple,
        record_only: ask.record_only,
        blocking: ask.blocking,
        expires_at,
        campaign_wait: campaign_wait.as_ref(),
        recipient: ask.recipient(),
        scope: if direct { Scope::Dm } else { Scope::Forum },
        stage_run_id: ask.stage_run_id,
    };
    match requests::store_once(tx, &new).await {
        Ok(Stored::Created(id)) => Ok((id, true, Publication::default())),
        Ok(Stored::Same(id, publication)) => Ok((id, false, *publication)),
        Ok(Stored::Conflict) => Err(AskError::Conflict),
        Err(error) => Err(AskError::Storage(error)),
    }
}
