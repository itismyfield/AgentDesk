//! Each retained or refused original owes one outbox notice; a local submit or a missing receipt
//! owes none.
use crate::services::turn_orchestrator::ChannelMailboxHandle;
use crate::services::turn_orchestrator::queued_head::v2_types::RESTART_KEYED_NOTICE;
use poise::serenity_prelude::Http;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::time::{Duration, Instant};

pub type HttpSource<'a> = &'a (dyn Fn() -> Option<Arc<Http>> + Sync);

/// Posts every owed retained notice and marks the attempted ones; the outbox's persistent dedupe
/// keeps a repeat after a crash, a restart or an attemptless entry to one post.
pub async fn drain(
    pool: &sqlx::PgPool,
    handle: &ChannelMailboxHandle,
    provider: &str,
    channel: u64,
    http: Option<HttpSource<'_>>,
) -> Result<usize, String> {
    // A closed Decision original leaves here, before its record could owe a resend notice; one
    // whose removal failed keeps its notice back until the next drain.
    let held = crate::services::discord::decision_drain::settle_channel(pool, handle, channel);
    let batch = owed(handle, held.await).await?;
    let http = http
        .filter(|_| !batch.1.is_empty())
        .and_then(|source| source());
    if batch.1.iter().any(|entry| {
        entry["input"]["attempt"].is_null()
            && entry["reason"]["reason"]
                .as_str()
                .is_some_and(|reason| reason.starts_with("start_rejected: "))
    }) {
        let (pool, handle, provider) = (pool.clone(), handle.clone(), provider.to_string());
        let count = batch.1.len();
        // Retention is already committed; outbox I/O must not hold the drive's next wake.
        tokio::spawn(async move {
            let work = finish(&pool, &handle, &provider, channel, &batch, http.as_deref());
            if let Err(error) = work.await {
                tracing::warn!(channel_id=channel,%error,"start failure notice remains owed");
            }
        });
        return Ok(count);
    }
    finish(pool, handle, provider, channel, &batch, http.as_deref()).await
}

pub async fn retry_keyed(
    pool: &sqlx::PgPool,
    handle: &ChannelMailboxHandle,
    provider: &str,
    channel: u64,
    http: Option<&Http>,
) -> Result<usize, String> {
    let held =
        crate::services::discord::decision_drain::settle_channel(pool, handle, channel).await;
    let mut batch = owed(handle, held).await?;
    batch
        .1
        .retain(|entry| entry["notice"]["kind"] == RESTART_KEYED_NOTICE);
    finish(pool, handle, provider, channel, &batch, http).await
}

/// The namespace and every retained or refused entry whose notice is still owed, except those
/// of the originals `held` names.
async fn owed(
    handle: &ChannelMailboxHandle,
    held: Vec<u64>,
) -> Result<(String, Vec<Value>), String> {
    let withheld = move |entry: &Value| {
        let members = entry["members"].as_array().into_iter().flatten();
        std::iter::once(&entry["input"]["original"]["message_id"])
            .chain(members.map(|member| &member["identity"]["primary"]))
            .filter_map(Value::as_u64)
            .any(|id| held.contains(&id))
    };
    handle
        .v2_request(move |slot| {
            let state = slot.as_ref().ok_or("no input owner")?.json()?;
            let namespace = state["namespace"].as_str().ok_or("missing namespace")?;
            let entries = ["retained_inputs", "refused_inputs", "refused_fronts"]
                .into_iter()
                .flat_map(|kept| state[kept].as_array().into_iter().flatten());
            let owed = entries
                .filter(|entry| {
                    (entry["disposition"] != "native_held"
                        || entry["notice"]["kind"] == RESTART_KEYED_NOTICE)
                        && entry["notice"]["enqueued"] != true
                        && !withheld(entry)
                })
                .cloned()
                .collect();
            Ok((namespace.to_string(), owed))
        })
        .await
}

async fn finish(
    pool: &sqlx::PgPool,
    handle: &ChannelMailboxHandle,
    provider: &str,
    channel: u64,
    (namespace, owed): &(String, Vec<Value>),
    http: Option<&Http>,
) -> Result<usize, String> {
    let until = Instant::now() + Duration::from_secs(2);
    let result = async {
        let notice = crate::services::discord::queue_io::retained_notice::enqueue;
        for entry in owed {
            let source = http.map(|http| (http, until));
            notice(pool, provider, channel, namespace, entry, source).await?;
            if entry["input"]["attempt"].is_null() {
                let identity = serde_json::from_value(entry["input"]["identity"].clone())
                    .map_err(|e| e.to_string())?;
                handle
                    .v2_request(move |slot| {
                        slot.as_mut()
                            .ok_or("no input owner")?
                            .attemptless_notice_enqueued(identity)
                    })
                    .await?;
                continue;
            }
            let restart_keyed = entry["notice"]["kind"] == RESTART_KEYED_NOTICE;
            let input = &entry["input"];
            let key = json!({"identity": input["identity"], "attempt": input["attempt"]});
            handle
                .v2_request(move |slot| {
                    let key = serde_json::from_value(key).map_err(|e| e.to_string())?;
                    let owner = slot.as_mut().ok_or("no input owner")?;
                    if restart_keyed {
                        owner.restart_notice_enqueued(&key)
                    } else {
                        owner.notice_enqueued(&key)
                    }
                })
                .await?;
        }
        Ok(owed.len())
    }
    .await;
    let channel_id = poise::serenity_prelude::ChannelId::new(channel);
    crate::services::discord::settle_v2_drops(Some(pool), handle, provider, channel_id).await;
    result
}

#[cfg(all(test, unix))]
#[path = "notice_tests.rs"]
mod tests;

#[cfg(any(test, feature = "test-support"))]
pub async fn drain_synchronously_for_tests(
    pool: &sqlx::PgPool,
    handle: &ChannelMailboxHandle,
    provider: &str,
    channel: u64,
) -> Result<usize, String> {
    let held = crate::services::discord::decision_drain::settle_channel(pool, handle, channel);
    let batch = owed(handle, held.await).await?;
    finish(pool, handle, provider, channel, &batch, None).await
}
