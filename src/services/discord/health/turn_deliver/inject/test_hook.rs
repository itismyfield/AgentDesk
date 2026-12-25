use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;

use super::super::{HumanInputRequest, StartAttempt};

static GATEWAYLESS: Mutex<Option<HashMap<u64, Arc<Notify>>>> = Mutex::new(None);

/// Lets the channel's deliver start run without a gateway context: the headless start's own
/// transition wait and mailbox claim, nothing after. The signal fires as each start begins.
pub(crate) fn start_without_gateway(channel_id: u64) -> Arc<Notify> {
    let mut starts = GATEWAYLESS.lock().unwrap_or_else(|e| e.into_inner());
    let starts = starts.get_or_insert_with(HashMap::new);
    starts.entry(channel_id).or_default().clone()
}

pub(in crate::services::discord::health::turn_deliver) fn start<'a>(
    shared: &'a crate::services::discord::SharedData,
    request: &'a HumanInputRequest,
    reservation: &'a crate::services::discord::router::HeadlessTurnReservation,
    metadata: &'a Option<serde_json::Value>,
) -> Option<impl std::future::Future<Output = StartAttempt> + 'a> {
    let starts = GATEWAYLESS.lock().unwrap_or_else(|e| e.into_inner());
    let begun = starts.as_ref()?.get(&request.channel_id.get())?.clone();
    Some(async move {
        see_start(shared, request, metadata).await;
        begun.notify_one();
        let channel = request.channel_id;
        let owner = poise::serenity_prelude::UserId::new(request.author_id);
        let claim = crate::services::discord::router::claim_reserved_headless_turn;
        match claim(shared, channel, owner, reservation, None).await {
            Ok(_) => StartAttempt::Started(reservation.turn_id(channel)),
            Err(_) => StartAttempt::Busy,
        }
    })
}

/// What one gatewayless start saw as it began: its GUID's episode and its prompt's contract.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StartSeen {
    pub episode: Option<String>,
    pub contract: Option<String>,
}

static STARTS_SEEN: Mutex<Vec<(u64, StartSeen, String)>> = Mutex::new(Vec::new());

async fn see_start(
    shared: &crate::services::discord::SharedData,
    request: &HumanInputRequest,
    metadata: &Option<serde_json::Value>,
) {
    let origin = metadata
        .as_ref()
        .and_then(|m| m.pointer("/human_input/origin_id"));
    let read = crate::db::imsg_reply::read_obligation;
    let episode = match (shared.pg_pool.as_ref(), origin.and_then(|o| o.as_str())) {
        (Some(pool), Some(origin)) => read(pool, origin).await.ok().flatten(),
        _ => None,
    };
    let lead = crate::services::imsg_reply::with_started_contract;
    let seen = StartSeen {
        episode: episode.and_then(|row| row.episode_key),
        contract: lead(None, Some(request.source.as_str()), metadata.as_ref()),
    };
    let mut starts = STARTS_SEEN.lock().unwrap_or_else(|e| e.into_inner());
    starts.push((request.channel_id.get(), seen, request.text.clone()));
}

pub(crate) fn starts_seen(channel_id: u64) -> Vec<StartSeen> {
    let starts = STARTS_SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let mine = starts.iter().filter(|(channel, ..)| *channel == channel_id);
    mine.map(|(_, seen, _)| seen.clone()).collect()
}

pub(crate) fn started_inputs(channel_id: u64) -> Vec<String> {
    let starts = STARTS_SEEN.lock().unwrap_or_else(|e| e.into_inner());
    starts
        .iter()
        .filter(|(channel, ..)| *channel == channel_id)
        .map(|(_, _, text)| text.clone())
        .collect()
}

pub(crate) fn clear(channel_id: u64) {
    let mut starts = GATEWAYLESS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(starts) = starts.as_mut() {
        starts.remove(&channel_id);
    }
}
