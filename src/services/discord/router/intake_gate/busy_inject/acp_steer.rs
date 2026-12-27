use super::{BusyOffer, Data, LiveText, body, offerable, readiness};
use crate::services::agy_acp::recorded_steering;
use crate::services::session_host::surface_policy::uses_relay;

pub(super) async fn offer(data: &Data, live: &LiveText<'_>) -> Option<BusyOffer> {
    use recorded_steering::SteeringOffer::{Held, Joined, Queue};
    let shared = &data.shared;
    if !uses_relay(&data.provider, live.channel_id.get())
        || !offerable(live, shared)
        || readiness(live).is_some()
    {
        return None;
    }
    let result = offer_body(
        shared,
        live.channel_id.get(),
        live.message.id.get(),
        live.text,
        async {
            let uploads = super::super::super::input_payload::prepare_busy_uploads(
                live.channel_id,
                live.uploads,
                shared.pg_pool.as_ref(),
            )
            .await
            .ok()?;
            offerable(live, shared).then(|| body(live, &uploads))
        },
    )
    .await?;
    match result {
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
        && crate::services::tui_o::writer::agy_delivery::custody_open(channel)
}

pub(in crate::services::discord) async fn offer_seat(
    shared: &super::SharedData,
    seat: &recorded_steering::Active,
    pool: &sqlx::PgPool,
    message: u64,
    input: String,
) -> recorded_steering::SteeringOffer {
    seat.offer(
        pool,
        &shared.token_hash,
        message,
        input,
        |action| shared.restart.input_grants.unless_stopped(action).is_some(),
        super::dispatched::record_joined,
    )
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
        return Some(offer_seat(shared, &seat, pool, message, content.await?).await);
    }
    let record = super::dispatched::record_joined;
    let provider = shared.provider.clone();
    Some(recorded_steering::prior_offer(pool, channel, message, provider, record).await)
}
