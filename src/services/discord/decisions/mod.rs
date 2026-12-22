pub(crate) mod discussion;
pub(crate) mod followup;
pub(crate) mod images;
pub(crate) mod ingress;
pub(crate) mod publication;
pub(crate) mod requester;
pub(crate) mod runtime;
pub(crate) mod worker;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::db::campaigns::validate_id;
use crate::db::decisions::requests::{
    self, CampaignWait, NewRequest, OptionRow, Publication, Stored,
};

#[derive(Debug, Deserialize)]
pub(crate) struct Target {
    pub channel_id: String,
}

#[derive(Debug, Deserialize)]
struct AskOption {
    label: String,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    detail: String,
    #[serde(default)]
    recommendation_percent: Option<i16>,
}

/// The body of an ask. It cannot name a category, a forum, an operator or a result.
#[derive(Debug, Deserialize)]
pub(crate) struct Ask {
    pub agent_id: String,
    #[serde(default)]
    pub target: Option<Target>,
    #[serde(default)]
    pub record_only: bool,
    #[serde(default)]
    pub provider_hint: Option<String>,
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
}

const MAX_OPTIONS: usize = 5;
const ASKED_LIMIT: usize = 1_400;

/// Whether a label or key reads as a bare option number, which a reply reserves for the ordinal.
fn reads_as_ordinal(name: &str) -> bool {
    let digits = name.strip_suffix('번').unwrap_or(name);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

impl Ask {
    fn fits(&self) -> bool {
        let options = self.options.iter().flat_map(|o| [&o.label, &o.detail]);
        let text = [
            &self.title,
            &self.context,
            &self.agent_id,
            &self.request_ref,
        ];
        let units = |text: &String| text.encode_utf16().count();
        options.chain(text).map(units).sum::<usize>() <= ASKED_LIMIT
    }

    /// The options as they are stored, or the first rule the ask breaks.
    fn stored_options(&self) -> Result<Vec<OptionRow>, &'static str> {
        if self.request_ref.trim().is_empty() || self.title.trim().is_empty() {
            return Err("ref_and_title_required");
        }
        if !(2..=MAX_OPTIONS).contains(&self.options.len()) {
            return Err("options_must_be_two_to_five");
        }
        let mut names: Vec<&str> = Vec::new();
        let mut options = Vec::new();
        for option in &self.options {
            let key = option.key.as_deref().map(str::trim);
            for name in std::iter::once(option.label.trim()).chain(key) {
                if name.is_empty() || reads_as_ordinal(name) || names.contains(&name) {
                    return Err("option_names_must_be_distinct_words");
                }
                names.push(name);
            }
            options.push(OptionRow {
                label: option.label.trim().to_string(),
                key: key.map(str::to_string),
                detail: option.detail.clone(),
                recommendation_percent: option.recommendation_percent,
            });
        }
        // The helper gives every option a percent or none; the server checks range and sum only.
        let percents: Vec<i16> = (options.iter())
            .filter_map(|option| option.recommendation_percent)
            .collect();
        let whole = percents.len() == options.len()
            && percents.iter().all(|percent| (0..=100).contains(percent))
            && percents.iter().sum::<i16>() == 100;
        if !percents.is_empty() && !whole {
            return Err("recommendation_must_cover_every_option_and_sum_to_100");
        }
        Ok(options)
    }

    fn bound_wait(&self, options: &[OptionRow]) -> Result<Option<CampaignWait>, &'static str> {
        let Some(asked) = &self.campaign_wait else {
            return Ok(None);
        };
        CampaignWait::deserialize(asked)
            .ok()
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
    /// The idempotency key is held by another payload or another capability.
    Conflict,
    Storage(sqlx::Error),
}

/// Stores an ask for the target the caller resolved, under the hash of its capability. The same
/// key, payload and capability answers the request already stored with its publication state.
pub(crate) async fn store(
    pool: &PgPool,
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
    let payload_sha256 = hex::encode(Sha256::digest(payload.to_string().as_bytes()));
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
        record_only: ask.record_only,
        campaign_wait: campaign_wait.as_ref(),
    };
    match requests::create_once(pool, &new).await {
        Ok(Stored::Created(id)) => Ok((id, true, Publication::default())),
        Ok(Stored::Same(id, publication)) => Ok((id, false, publication)),
        Ok(Stored::Conflict) => Err(AskError::Conflict),
        Err(error) => Err(AskError::Storage(error)),
    }
}

#[cfg(test)]
#[path = "ask_tests.rs"]
mod tests;
