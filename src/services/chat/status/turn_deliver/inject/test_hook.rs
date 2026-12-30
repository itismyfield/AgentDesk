use crate::domain::ids::UserId;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;

use super::super::{HumanInputRequest, StartAttempt};

static GATEWAYLESS: Mutex<Option<HashMap<u64, Arc<Notify>>>> = Mutex::new(None);

pub fn start_without_gateway(channel_id: u64) -> Arc<Notify> {
    let mut starts = GATEWAYLESS.lock().unwrap_or_else(|e| e.into_inner());
    let starts = starts.get_or_insert_with(HashMap::new);
    starts.entry(channel_id).or_default().clone()
}

pub(in crate::services::chat::status::turn_deliver) fn start<'a>(
    shared: &'a Arc<crate::services::chat::SharedData>,
    request: &'a HumanInputRequest,
    reservation: &'a crate::services::chat::input::HeadlessTurnReservation,
) -> Option<impl std::future::Future<Output = StartAttempt> + 'a> {
    let starts = GATEWAYLESS.lock().unwrap_or_else(|e| e.into_inner());
    let begun = starts.as_ref()?.get(&request.channel_id.get())?.clone();
    Some(async move {
        STARTS_SEEN
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((request.channel_id.get(), request.text.clone()));
        begun.notify_one();
        let channel = request.channel_id;
        let owner = UserId::new(request.author_id);
        let claim = crate::services::chat::input::claim_reserved_headless_turn;
        let recorded = cfg!(unix) && crate::services::imsg_reply::agy_input::claimed().is_some();
        if !recorded
            && claim(shared, channel, owner, reservation, None)
                .await
                .is_ok()
        {
            return StartAttempt::Started(reservation.turn_id(channel));
        }
        #[cfg(unix)]
        {
            use crate::services::chat::input::start::owner_start;
            owner_start(
                (shared, channel, reservation),
                &request.text,
                (request.author_id, &request.source),
                (Some(&request.source), request.metadata.as_ref()),
                (request.channel_name_hint.as_deref(), None),
            )
            .await
            .map_or(StartAttempt::Busy, Into::into)
        }
        #[cfg(not(unix))]
        StartAttempt::Busy
    })
}

static STARTS_SEEN: Mutex<Vec<(u64, String)>> = Mutex::new(Vec::new());

pub fn started_inputs(channel_id: u64) -> Vec<String> {
    let starts = STARTS_SEEN.lock().unwrap_or_else(|e| e.into_inner());
    starts
        .iter()
        .filter(|(channel, ..)| *channel == channel_id)
        .map(|(_, text)| text.clone())
        .collect()
}

pub fn clear(channel_id: u64) {
    let mut starts = GATEWAYLESS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(starts) = starts.as_mut() {
        starts.remove(&channel_id);
    }
}
