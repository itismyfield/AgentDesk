use super::dispatched::record_joined;
use super::live::{BusyOffer, LiveText, body, offerable, readiness};
use crate::domain::provider::ProviderKind;
use crate::services::agy_acp::recorded_steering;
use crate::services::chat::queue::input_owner::restart_gate::inflight;
use crate::services::chat::{Data, SharedData};
use crate::services::session_host::surface_policy::uses_relay;
use std::sync::Arc;

pub(super) async fn offer(data: &Data, live: &LiveText<'_>) -> Option<BusyOffer> {
    use recorded_steering::SteeringOffer::{Held, Joined, Queue};
    let shared = &data.shared;
    let (channel, message) = (live.channel_id.get(), live.message_id.get());
    if !uses_relay(&data.provider, channel) || !offerable(live, shared) || readiness(live).is_some()
    {
        return None;
    }
    let content = async {
        let uploads = super::super::super::input_payload::prepare_busy_uploads(
            live.channel_id,
            live.uploads,
            shared.pg_pool.as_ref(),
        )
        .await
        .ok()?;
        offerable(live, shared).then(|| body(live, &uploads))
    };
    match offer_body(shared, channel, message, live.text, content).await? {
        Queue => None,
        Joined => Some(BusyOffer::Joined),
        Held => Some(BusyOffer::Held),
    }
}

pub(in crate::services::chat::input) fn steerable(provider: &ProviderKind, channel: u64) -> bool {
    uses_relay(provider, channel) && crate::services::chat::agy_delivery::custody_open(channel)
}

pub async fn offer_seat(
    shared: &Arc<SharedData>,
    (channel, seat): (u64, &recorded_steering::Active),
    pool: &sqlx::PgPool,
    message: u64,
    input: String,
) -> recorded_steering::SteeringOffer {
    use crate::domain::ids::ChannelId;
    use crate::services::chat::input::start::provider_dispatch::owner_input::drive;
    use crate::services::chat::queue::input_owner::{drive::steer_waiting, ingress};
    let id = ChannelId::new(channel);
    if shared.provider == ProviderKind::Antigravity
        && message != seat.primary_message()
        && (ingress::adopt(shared, &shared.provider, id).await != Ok(true)
            || !Box::pin(steer_waiting(drive(shared, id))).await)
    {
        return recorded_steering::prior_offer(
            pool,
            channel,
            message,
            shared.provider.clone(),
            record_joined,
        )
        .await;
    }
    submit(shared, (channel, seat), pool, message, input).await
}

pub(in crate::services::chat::input) async fn submit(
    shared: &Arc<SharedData>,
    (channel, seat): (u64, &recorded_steering::Active),
    pool: &sqlx::PgPool,
    message: u64,
    input: String,
) -> recorded_steering::SteeringOffer {
    use crate::services::chat::queue::input_owner::target;
    let exclusive =
        target::exclusive(Some(pool), channel, Some(seat.primary_message()), None).await;
    let token = &shared.token_hash;
    let admit = |action: &mut dyn FnMut()| {
        shared
            .restart
            .input_grants
            .unless_stopped(|| {
                if exclusive || inflight(shared.provider.as_str(), token, channel) {
                    return false;
                }
                action();
                true
            })
            .unwrap_or(false)
    };
    seat.offer(pool, token, message, input, admit, record_joined)
        .await
}

pub async fn offer_body(
    shared: &Arc<SharedData>,
    channel: u64,
    message: u64,
    text: &str,
    content: impl Future<Output = Option<String>>,
) -> Option<recorded_steering::SteeringOffer> {
    use recorded_steering::SteeringOffer::{Held, Queue};
    if !steerable(&shared.provider, channel) {
        return None;
    }
    if crate::services::agy_acp::plan::independent_task(&shared.provider, text) {
        return Some(Queue);
    }
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Some(Held);
    };
    if let Some(seat) = recorded_steering::active(channel) {
        return Some(offer_seat(shared, (channel, &seat), pool, message, content.await?).await);
    }
    let provider = shared.provider.clone();
    Some(recorded_steering::prior_offer(pool, channel, message, provider, record_joined).await)
}
