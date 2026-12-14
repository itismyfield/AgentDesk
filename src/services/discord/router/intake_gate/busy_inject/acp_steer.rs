use super::{Data, InjectAttempt, LiveText, body, offerable, readiness};
use crate::services::agy_acp::{recorded_steering, steering::owns_message};
use crate::services::provider::ProviderKind;

pub(super) async fn offer(data: &Data, live: &LiveText<'_>) -> Option<InjectAttempt> {
    use recorded_steering::SteeringOffer::{Held, Joined, Queue};
    let shared = &data.shared;
    if !steers_person(
        &data.provider,
        live.message.author.bot,
        live.author_is_allowed_automation,
    ) || !offerable(live, shared)
        || readiness(live).is_some()
    {
        return None;
    }
    let pool = shared.pg_pool.as_ref()?;
    let channel = live.channel_id.get();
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
    } else if crate::services::tui_o::cutover::boot_snapshot()
        .is_some_and(|snapshot| snapshot.agy_target(channel).is_some())
        || crate::services::discord::inflight::load_inflight_state_read_only(
            &ProviderKind::Antigravity,
            channel,
        )
        .is_some_and(|state| state.agy_recorded_output)
    {
        match owns_message(pool, channel, message).await {
            Ok(true) => Joined,
            Ok(false) => Queue,
            Err(_) => Held,
        }
    } else {
        Queue
    };
    match result {
        Queue => None,
        Joined => Some(InjectAttempt::Injected { turn_id: None }),
        Held => Some(InjectAttempt::OwnerFailed { turn_id: None }),
    }
}

fn steers_person(provider: &ProviderKind, bot: bool, automation: bool) -> bool {
    crate::services::agy_acp::plan::allows_input(true, provider, !bot && !automation, false)
}

#[test]
fn only_person_written_discord_input_can_offer_steering() {
    assert!(steers_person(&ProviderKind::Antigravity, false, false));
    assert!(!steers_person(&ProviderKind::Antigravity, true, false));
    assert!(!steers_person(&ProviderKind::Antigravity, false, true));
    assert!(!steers_person(&ProviderKind::Claude, false, false));
}
