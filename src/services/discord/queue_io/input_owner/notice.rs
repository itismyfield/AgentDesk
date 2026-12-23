//! Each retained or refused original owes one outbox notice; a local submit or a missing receipt
//! owes none.
use crate::services::turn_orchestrator::ChannelMailboxHandle;
use serde_json::{Value, json};
use crate::services::discord::SharedData;
use poise::serenity_prelude::Http;

/// Posts every owed retained notice and marks the attempted ones; the outbox's persistent dedupe
/// keeps a repeat after a crash, a restart or an attemptless entry to one post.
pub async fn drain(
    pool: &sqlx::PgPool,
    handle: &ChannelMailboxHandle,
    provider: &str,
    channel: u64,
    runtime: Option<&SharedData>,
) -> Result<usize, String> {
    // A closed Decision original leaves here, before its record could owe a resend notice; one
    // whose removal failed keeps its notice back until the next drain.
    let held = crate::services::discord::decision_drain::settle_channel(pool, handle, channel);
    let (namespace, owed) = owed(handle, held.await).await?;
    let http = runtime.filter(|_| !owed.is_empty()).and_then(SharedData::serenity_http_or_token_fallback);
    if owed.iter().any(|entry| {
        entry["input"]["attempt"].is_null()
            && entry["reason"]["reason"]
                .as_str()
                .is_some_and(|reason| reason.starts_with("start_rejected: "))
    }) {
        let (pool, handle, provider) = (pool.clone(), handle.clone(), provider.to_string());
        let count = owed.len();
        // Retention is already committed; outbox I/O must not hold the drive's next wake.
        tokio::spawn(async move {
            if let Err(error) = finish(&pool, &handle, &provider, channel, &namespace, &owed, http.as_deref()).await
            {
                tracing::warn!(channel_id=channel,%error,"start failure notice remains owed");
            }
        });
        return Ok(count);
    }
    finish(pool, handle, provider, channel, &namespace, &owed, http.as_deref()).await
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
                    entry["disposition"] != "native_held"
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
    namespace: &str,
    owed: &[Value],
    http: Option<&Http>,
) -> Result<usize, String> {
    let told = tell(pool, handle, provider, channel, namespace, owed, http).await;
    // A told proven-unsent input, or a removal still owed, gets its receipt even when a notice failed.
    let channel_id = poise::serenity_prelude::ChannelId::new(channel);
    crate::services::discord::settle_v2_drops(Some(pool), handle, provider, channel_id).await;
    told.map(|()| owed.len())
}

async fn tell(
    pool: &sqlx::PgPool,
    handle: &ChannelMailboxHandle,
    provider: &str,
    channel: u64,
    namespace: &str,
    owed: &[Value],
    http: Option<&Http>,
) -> Result<(), String> {
    let notice = crate::services::discord::queue_io::retained_notice::enqueue;
    let lookup = http.map(|http| (http, tokio::time::Instant::now() + std::time::Duration::from_secs(2)));
    for entry in owed {
        notice(pool, provider, channel, namespace, entry, lookup).await?;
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
        let key =
            json!({"identity": entry["input"]["identity"], "attempt": entry["input"]["attempt"]});
        handle
            .v2_request(move |slot| {
                let key = serde_json::from_value(key).map_err(|e| e.to_string())?;
                slot.as_mut().ok_or("no input owner")?.notice_enqueued(&key)
            })
            .await?;
    }
    Ok(())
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
    let (namespace, owed) = owed(handle, held.await).await?;
    finish(pool, handle, provider, channel, &namespace, &owed, None).await
}
