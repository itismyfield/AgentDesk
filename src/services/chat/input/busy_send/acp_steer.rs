use super::dispatched::record_joined;
use super::live::{BusyOffer, LiveText, body, offerable, readiness};
use crate::domain::ids::{MessageId, UserId};
use crate::domain::provider::ProviderKind;
use crate::services::agy_acp::recorded_steering;
use crate::services::chat::input::{answer_style::build_headless_trigger_context, input_payload};
use crate::services::chat::queue::input_owner::restart_gate::inflight;
use crate::services::chat::{Data, SharedData};
use crate::services::session_host::surface_policy::uses_relay;
use crate::services::turn_orchestrator::Intervention;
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
        let uploads = super::super::input_payload::prepare_busy_uploads(
            live.channel_id,
            live.uploads,
            shared.pg_pool.as_ref(),
        )
        .await
        .ok()?;
        offerable(live, shared).then(|| {
            let input = super::super::busy_queue::spec(live).into_intervention();
            (body(live, &uploads), input)
        })
    };
    match offer_body(shared, channel, message, live.text, content).await? {
        Queue => None,
        Joined => Some(BusyOffer::Joined),
        Held => Some(BusyOffer::Held),
    }
}

pub(in crate::services::chat::input) fn steerable(provider: &ProviderKind, channel: u64) -> bool {
    uses_relay(provider, channel)
        && crate::services::chat::agy_delivery::custody_for(channel, provider.as_str())
}

pub(in crate::services::chat::input) fn headless_input(
    message: MessageId,
    owner: UserId,
    text: &str,
    source: Option<&str>,
    metadata: Option<&serde_json::Value>,
) -> Intervention {
    crate::services::chat::mailbox_ops::soft_input(
        message,
        owner,
        crate::services::chat::decision_drain::turn_input(text),
        metadata,
        Some("http_start"),
        build_headless_trigger_context(source, metadata),
    )
}

pub(in crate::services::chat::input) fn headless_steering(
    message: MessageId,
    owner: UserId,
    name: &str,
    text: &str,
    source: Option<&str>,
    metadata: Option<&serde_json::Value>,
) -> (String, Intervention) {
    let input = headless_input(message, owner, text, source, metadata);
    let mut metadata = metadata.cloned();
    if let Some(serde_json::Value::Object(fields)) = metadata.as_mut() {
        fields.remove("human_input");
    }
    let metadata = metadata.filter(|value| value.as_object().is_none_or(|f| !f.is_empty()));
    let context = build_headless_trigger_context(source, metadata.as_ref());
    let body = input_payload::render_input_chunks(&[], context, input.text.clone());
    (
        input_payload::steering_frame("http_start", owner.get(), name, &body),
        input,
    )
}

pub async fn offer_seat(
    shared: &Arc<SharedData>,
    (channel, seat): (u64, &recorded_steering::Active),
    pool: &sqlx::PgPool,
    message: u64,
    input: (String, Option<String>),
) -> recorded_steering::SteeringOffer {
    use crate::domain::ids::ChannelId;
    use crate::services::chat::queue::input_owner::ingress;
    let id = ChannelId::new(channel);
    if message != seat.primary_message()
        && (!shared.joins_turn(channel).await
            || ingress::adopt(shared, &shared.provider, id).await != Ok(true)
            || !(shared.runtime_ports.steer_waiting)(shared, id).await)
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

pub(crate) async fn submit(
    shared: &Arc<SharedData>,
    (channel, seat): (u64, &recorded_steering::Active),
    pool: &sqlx::PgPool,
    message: u64,
    input: (String, Option<String>),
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
    content: impl Future<Output = Option<(String, Intervention)>>,
) -> Option<recorded_steering::SteeringOffer> {
    use recorded_steering::SteeringOffer::{Held, Queue};
    if !steerable(&shared.provider, channel) {
        return None;
    }
    if !crate::services::chat::queue::input_owner::origin::joins_text(text) {
        return Some(Queue);
    }
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Some(Held);
    };
    if let Some(seat) = recorded_steering::active_for(channel, shared.provider.as_str()) {
        let (frame, input) = content.await?;
        let target = (channel, &*seat);
        use crate::services::chat::agy_delivery::projection::save_steering;
        let saved = save_steering(channel.into(), &frame, &input);
        return Some(offer_seat(shared, target, pool, message, (frame, saved)).await);
    }
    let provider = shared.provider.clone();
    Some(recorded_steering::prior_offer(pool, channel, message, provider, record_joined).await)
}
