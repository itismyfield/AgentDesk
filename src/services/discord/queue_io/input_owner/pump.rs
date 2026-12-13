//! One attempt at a time per physical writer: the pump reserves the owner's head for a prepared
//! payload and runs its effect, while attempts on other writers run meanwhile.
#![cfg(unix)]
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use super::drive::FrontClaim;
use super::effect::{self, Clock, Completion, Leaf, OwnedCompletion, PreparedPayload, parse};
use super::refusal::InputRefusal;
use super::target::TargetKey;
use crate::services::turn_orchestrator::ChannelMailboxHandle;

type Lane = tokio::sync::Mutex<()>;

fn lane(key: TargetKey) -> Arc<Lane> {
    static LANES: OnceLock<Mutex<HashMap<TargetKey, Weak<Lane>>>> = OnceLock::new();
    let mut lanes = LANES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    lanes.retain(|_, lane| lane.strong_count() > 0);
    if let Some(lane) = lanes.get(&key).and_then(Weak::upgrade) {
        return lane;
    }
    let lane = Arc::new(Lane::default());
    lanes.insert(key, Arc::downgrade(&lane));
    lane
}

/// Reserves the owner's head for `prepared` and runs `leaf` on its frame, unsplit. The owner,
/// not the pump, picks which original the attempt carries.
#[cfg(any(test, feature = "test-support"))]
pub async fn submit(
    mailbox: &ChannelMailboxHandle,
    prepared: PreparedPayload,
    clock: Clock,
    leaf: Leaf,
) -> Result<Completion, String> {
    submit_front(mailbox, None, prepared, clock, leaf).await
}

/// As `submit`; given a turn's claim on the owner's front, that front is reserved once, never one
/// the queue moved since the claim.
pub async fn submit_front(
    mailbox: &ChannelMailboxHandle,
    claim: Option<FrontClaim>,
    prepared: PreparedPayload,
    clock: Clock,
    leaf: Leaf,
) -> Result<Completion, String> {
    submit_front_typed(mailbox, claim, prepared, clock, leaf)
        .await
        .map(OwnedCompletion::into_legacy)
        .map_err(Into::into)
}

pub async fn submit_front_typed(
    mailbox: &ChannelMailboxHandle,
    claim: Option<FrontClaim>,
    prepared: PreparedPayload,
    clock: Clock,
    leaf: Leaf,
) -> Result<OwnedCompletion, InputRefusal> {
    let attribution = serde_json::json!({"sources": prepared.sources});
    submit_with_attribution(mailbox, claim, prepared, attribution, clock, leaf).await
}

async fn submit_with_attribution(
    mailbox: &ChannelMailboxHandle,
    claim: Option<FrontClaim>,
    prepared: PreparedPayload,
    attribution: serde_json::Value,
    clock: Clock,
    leaf: Leaf,
) -> Result<OwnedCompletion, InputRefusal> {
    let lane = lane(TargetKey::of(&prepared.attempt)?);
    let _writer = lane.lock().await;
    reserve(mailbox, claim, prepared, attribution).await?;
    effect::run_typed(mailbox, clock, leaf).await
}

async fn reserve(
    mailbox: &ChannelMailboxHandle,
    claim: Option<FrontClaim>,
    prepared: PreparedPayload,
    attribution: serde_json::Value,
) -> Result<(), InputRefusal> {
    let PreparedPayload {
        frame,
        sources: _,
        attempt,
    } = prepared;
    let followers = claim.as_ref().map_or(&[][..], FrontClaim::followers);
    let payload = serde_json::json!({
        "digest": format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(frame.as_bytes())),
        "frame": frame,
        "attribution": attribution,
        "followers": followers,
    });
    mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            let (attempt, payload) = (parse(attempt)?, parse(payload)?);
            let reserved = match claim {
                Some(claim) => {
                    owner.reserve_claimed_typed((claim.front(), claim.number()), attempt, payload)
                }
                None => owner.reserve_typed(attempt, payload),
            };
            if let Err(error) = reserved {
                return Ok(Err(error));
            }
            if owner.json()?["head_injection"]["payload"]["attribution"]
                .get("native_intent")
                .is_some()
            {
                owner.native_intent()?;
            }
            Ok(Ok(()))
        })
        .await?
        .map_err(Into::into)
}

pub async fn submit_native_front(
    mailbox: &ChannelMailboxHandle,
    claim: Option<FrontClaim>,
    prepared: PreparedPayload,
    intent: crate::services::tui_input::human_frame::history::v2::native::Intent,
    clock: Clock,
    leaf: Leaf,
) -> Result<Completion, String> {
    submit_native_front_typed(mailbox, claim, prepared, intent, clock, leaf)
        .await
        .map(OwnedCompletion::into_legacy)
        .map_err(Into::into)
}

pub async fn submit_native_front_typed(
    mailbox: &ChannelMailboxHandle,
    claim: Option<FrontClaim>,
    prepared: PreparedPayload,
    intent: crate::services::tui_input::human_frame::history::v2::native::Intent,
    clock: Clock,
    leaf: Leaf,
) -> Result<OwnedCompletion, InputRefusal> {
    let attribution = intent.attribution(&prepared.sources);
    submit_with_attribution(mailbox, claim, prepared, attribution, clock, leaf).await
}

#[cfg(test)]
#[path = "pump_tests.rs"]
mod tests;
