use crate::services::chat::SharedData;
use crate::services::chat::queue::setup_notice::{clear_setup, clear_setup_later};
use crate::services::turn_orchestrator::ChannelMailboxHandle;
use adk_engine::services::turn_cancel_queue_guard::close_unstarted;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::time::{Duration, Instant};

const WAITING: &str = "waits_in_queue";

pub async fn drain(
    pool: &sqlx::PgPool,
    handle: &ChannelMailboxHandle,
    provider: &str,
    channel: u64,
    runtime: Option<&Arc<SharedData>>,
) -> Result<usize, String> {
    let held = crate::services::chat::decision_drain::settle_channel(pool, handle, channel);
    let batch = owed(handle, held.await).await?;
    if batch.1.iter().any(|entry| {
        entry["input"]["attempt"].is_null()
            && entry["reason"]["reason"]
                .as_str()
                .is_some_and(|reason| reason.starts_with("start_rejected: "))
    }) {
        let (pool, handle, provider) = (pool.clone(), handle.clone(), provider.to_string());
        let (count, runtime) = (batch.1.len(), runtime.cloned());
        tokio::spawn(async move {
            let work = finish(
                &pool,
                &handle,
                &provider,
                channel,
                &batch,
                runtime.as_deref(),
            );
            if let Err(error) = work.await {
                tracing::warn!(channel_id=channel,%error,"start failure notice remains owed");
            }
        });
        return Ok(count);
    }
    finish(
        pool,
        handle,
        provider,
        channel,
        &batch,
        runtime.map(|r| &**r),
    )
    .await
}

async fn owed(
    handle: &ChannelMailboxHandle,
    held: Vec<u64>,
) -> Result<(String, Vec<Value>, bool), String> {
    let withheld = move |entry: &Value| {
        let members = entry["members"].as_array().into_iter().flatten();
        std::iter::once(&entry["input"]["original"]["message_id"])
            .chain(members.map(|member| &member["identity"]["primary"]))
            .filter_map(Value::as_u64)
            .any(|id| held.contains(&id))
    };
    handle
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no input owner")?;
            let state = owner.json()?;
            let waiting = owner.owed_setup_notice()?.map(|mut entry| {
                entry[WAITING] = true.into();
                entry
            });
            let namespace = state["namespace"].as_str().ok_or("missing namespace")?;
            let entries = ["retained_inputs", "refused_inputs", "refused_fronts"]
                .into_iter()
                .flat_map(|kept| state[kept].as_array().into_iter().flatten());
            let owed = entries
                .chain(&waiting)
                .filter(|entry| {
                    entry["notice"]["kind"] != ""
                        && entry["notice"]["enqueued"] != true
                        && !withheld(entry)
                })
                .cloned()
                .collect();
            Ok((
                namespace.to_string(),
                owed,
                owner.has_delivered_setup_notice(),
            ))
        })
        .await
}

async fn finish(
    pool: &sqlx::PgPool,
    handle: &ChannelMailboxHandle,
    provider: &str,
    channel: u64,
    (namespace, owed, clear): &(String, Vec<Value>, bool),
    runtime: Option<&SharedData>,
) -> Result<usize, String> {
    if *clear {
        if runtime.is_some() {
            clear_setup_later(pool, handle, provider, channel);
        } else if let Err(error) = clear_setup(pool, handle, provider, channel).await {
            tracing::warn!(channel_id=channel,%error,"held notice cleanup remains owed");
        }
    }
    let until = Instant::now() + Duration::from_secs(2);
    let result = async {
        let notice = crate::services::chat::queue::retained_notice::enqueue;
        for entry in owed {
            let source = runtime.map(|runtime| (runtime, until));
            notice(pool, provider, channel, namespace, entry, source).await?;
            if entry[WAITING] == true {
                let message = entry["input"]["identity"]["primary"].as_u64();
                handle
                    .v2_request(move |slot| {
                        slot.as_mut()
                            .ok_or("no input owner")?
                            .setup_notice_sent(message.ok_or("missing waiting input")?)
                    })
                    .await?;
                continue;
            }
            if entry["input"]["attempt"].is_null() {
                let identity = serde_json::from_value(entry["input"]["identity"].clone())
                    .map_err(|e| e.to_string())?;
                if entry["disposition"] != "opaque_unsent" {
                    let members = entry["members"].as_array().into_iter().flatten();
                    let mut ids = Vec::new();
                    for item in std::iter::once(&entry["input"]).chain(members) {
                        let key = &item["identity"];
                        let sources = key["sources"].as_array().into_iter().flatten();
                        ids.extend(key["primary"].as_u64());
                        ids.extend(sources.filter_map(|s| s["message_id"].as_u64()));
                    }
                    close_unstarted(Some(pool), channel, ids.into_iter()).await?;
                }
                handle
                    .v2_request(move |slot| {
                        slot.as_mut()
                            .ok_or("no input owner")?
                            .attemptless_notice_enqueued(identity)
                    })
                    .await?;
                continue;
            }
            let input = &entry["input"];
            let key = json!({"identity": input["identity"], "attempt": input["attempt"]});
            handle
                .v2_request(move |slot| {
                    let key = serde_json::from_value(key).map_err(|e| e.to_string())?;
                    slot.as_mut().ok_or("no input owner")?.notice_enqueued(&key)
                })
                .await?;
        }
        Ok(owed.len())
    }
    .await;
    let channel_id = crate::domain::ids::ChannelId::new(channel);
    crate::services::chat::settle_v2_drops(Some(pool), handle, provider, channel_id).await;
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
    let held = crate::services::chat::decision_drain::settle_channel(pool, handle, channel);
    let batch = owed(handle, held.await).await?;
    finish(pool, handle, provider, channel, &batch, None).await
}
