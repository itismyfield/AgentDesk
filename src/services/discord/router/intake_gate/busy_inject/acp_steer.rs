use super::dispatched::record_joined;
use super::{BusyOffer, Data, LiveText, body, offerable, readiness};
use crate::services::agy_acp::recorded_steering;
use crate::services::discord::queue_io::input_owner::restart_gate::inflight;
use crate::services::session_host::surface_policy::uses_relay;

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

pub(in crate::services::discord::router) fn steerable(
    shared: &super::SharedData,
    channel: u64,
) -> bool {
    uses_relay(&shared.provider, channel)
        && crate::services::discord::agy_delivery::custody_open(channel)
}

pub(in crate::services::discord) async fn offer_seat(
    shared: &super::SharedData,
    (channel, seat): (u64, &recorded_steering::Active),
    pool: &sqlx::PgPool,
    message: u64,
    input: String,
) -> recorded_steering::SteeringOffer {
    let token = &shared.token_hash;
    let earlier = crate::services::discord::queue_io::waiting_inputs::earlier_steering_input(
        shared,
        crate::domain::ids::ChannelId::new(channel),
        message,
    )
    .await
    .unwrap_or(true);
    let admit = |action: &mut dyn FnMut()| {
        shared
            .restart
            .input_grants
            .unless_stopped(|| {
                if earlier || inflight(shared.provider.as_str(), token, channel) {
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

pub(in crate::services::discord::router) async fn offer_body(
    shared: &super::SharedData,
    channel: u64,
    message: u64,
    text: &str,
    content: impl Future<Output = Option<String>>,
) -> Option<recorded_steering::SteeringOffer> {
    use recorded_steering::SteeringOffer::{Held, Queue};
    if !steerable(shared, channel) {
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
