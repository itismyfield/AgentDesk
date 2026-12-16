use super::{Data, InjectAttempt, LiveText, body, offerable, readiness};
use crate::services::agy_acp::{recorded_steering, steering::owns_message};
use crate::services::provider::ProviderKind;

pub(super) async fn offer(data: &Data, live: &LiveText<'_>) -> Option<InjectAttempt> {
    use recorded_steering::SteeringOffer::{Held, Joined, Queue};
    let shared = &data.shared;
    if data.provider != ProviderKind::Antigravity
        || !offerable(live, shared)
        || readiness(live).is_some()
    {
        return None;
    }
    let channel = live.channel_id.get();
    crate::services::discord::inflight::load_inflight_state_read_only(
        &ProviderKind::Antigravity,
        channel,
    )
    .filter(|state| state.agy_recorded_output)?;
    let pool = shared.pg_pool.as_ref()?;
    let message = live.message.id.get();
    let result = if let Some(seat) = recorded_steering::active(channel) {
        let uploads = super::super::super::input_payload::prepare_busy_uploads(
            live.channel_id,
            live.uploads,
            Some(pool),
        )
        .await
        .ok()?;
        if !offerable(live, shared) {
            return None;
        }
        seat.offer(pool, &shared.token_hash, message, body(live, &uploads))
            .await
    } else {
        match owns_message(pool, channel, message).await {
            Ok(true) => Joined,
            Ok(false) => Queue,
            Err(_) => Held,
        }
    };
    match result {
        Queue => None,
        Joined => Some(InjectAttempt::Injected { turn_id: None }),
        Held => Some(InjectAttempt::OwnerFailed { turn_id: None }),
    }
}
