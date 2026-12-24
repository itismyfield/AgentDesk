//! One attempt at a time per physical writer: the pump reserves the owner's head for a prepared
//! payload and runs its effect, while attempts on other writers run meanwhile.
#![cfg(unix)]
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use super::cold::Settler;
use super::drive::FrontClaim;
use super::effect::{self, Clock, Completion, Leaf, PreparedPayload, parse};
use super::refusal::Failure;
use super::target::TargetKey;
use crate::services::turn_orchestrator::ChannelMailboxHandle;
use crate::services::turn_orchestrator::queued_head::v2_types::{
    self, AttemptIdentity, AttemptRef,
};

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
) -> Result<Completion, Failure> {
    submit_front(mailbox, None, prepared, clock, leaf).await
}

/// As `submit`; given a turn's claim on the owner's front, that front is reserved once, never one
/// the queue moved since the claim.
#[cfg(any(test, feature = "test-support"))]
pub async fn submit_front(
    mailbox: &ChannelMailboxHandle,
    claim: Option<FrontClaim>,
    prepared: PreparedPayload,
    clock: Clock,
    leaf: Leaf,
) -> Result<Completion, Failure> {
    let attribution = serde_json::json!({"sources": prepared.sources});
    let unowned = Settler::Unowned(clock.clone());
    submit_with_attribution(mailbox, claim, prepared, attribution, clock, leaf, unowned).await
}

async fn submit_with_attribution(
    mailbox: &ChannelMailboxHandle,
    claim: Option<FrontClaim>,
    prepared: PreparedPayload,
    attribution: serde_json::Value,
    clock: Clock,
    leaf: Leaf,
    settler: Settler,
) -> Result<Completion, Failure> {
    let lane = lane(TargetKey::of(&prepared.attempt)?);
    let _writer = lane.lock().await;
    let key = reserve(mailbox, claim, prepared, attribution).await?;
    effect::run_with_owner(mailbox, clock, leaf, settler, Some(key)).await
}

async fn reserve(
    mailbox: &ChannelMailboxHandle,
    claim: Option<FrontClaim>,
    prepared: PreparedPayload,
    attribution: serde_json::Value,
) -> Result<AttemptRef, Failure> {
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
            let attempt: AttemptIdentity = parse(attempt)?;
            let payload: v2_types::PreparedPayload = parse(payload)?;
            let front = (claim.as_ref().map(|claim| &claim.front().1))
                .or_else(|| owner.snapshot.items.first());
            if payload.attribution.get("native_intent").is_some()
                && let Some(front) = front
            {
                payload.native_episode(front.message_id)?;
            }
            let nonce = attempt.nonce.clone();
            let reserved = match claim {
                Some(claim) => {
                    owner.reserve_claimed((claim.front(), claim.number()), attempt, payload)
                }
                None => owner.reserve_typed(attempt, payload),
            };
            if reserved.is_err()
                && let Err(error) = owner.release_unconfirmed(&nonce)
            {
                tracing::warn!(%error, "an unconfirmed reservation stays at the queue front");
            }
            Ok(reserved)
        })
        .await
        .map_err(Failure::before_key)?
        .map_err(Failure::before_effect)
}

#[cfg(any(test, feature = "test-support"))]
pub async fn submit_native_front(
    mailbox: &ChannelMailboxHandle,
    claim: Option<FrontClaim>,
    prepared: PreparedPayload,
    intent: crate::services::tui_input::human_frame::history::v2::native::Intent,
    clock: Clock,
    leaf: Leaf,
) -> Result<Completion, Failure> {
    let attribution = intent.attribution(&prepared.sources);
    let unowned = Settler::Unowned(clock.clone());
    submit_with_attribution(mailbox, claim, prepared, attribution, clock, leaf, unowned).await
}

pub async fn submit_channel_front(
    mailbox: &ChannelMailboxHandle,
    claim: Option<FrontClaim>,
    prepared: PreparedPayload,
    intent: crate::services::tui_input::human_frame::history::v2::native::Intent,
    clock: Clock,
    leaf: Leaf,
    (owner, shutdown): (
        Arc<crate::services::discord::native_owners::ChannelOwner>,
        crate::services::discord::grant_fence::GrantFence,
    ),
) -> Result<Completion, Failure> {
    let attribution = intent.attribution(&prepared.sources);
    submit_with_attribution(
        mailbox,
        claim,
        prepared,
        attribution,
        clock,
        leaf,
        Settler::Native(owner, shutdown),
    )
    .await
}

#[cfg(any(test, feature = "test-support"))]
#[path = "pump_tests.rs"]
mod tests;
#[cfg(feature = "test-support")]
pub use tests::physical_writer_refusals;
