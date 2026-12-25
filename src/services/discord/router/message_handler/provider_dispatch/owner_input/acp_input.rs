use super::*;
use crate::domain::retry_wait::RetryCause;
use crate::services::agy_acp::recorded_steering::active;
use crate::services::discord::router::message_handler::intake_turn::replay_start::{
    OwnedEnd, OwnedInput,
};
use crate::services::imsg_reply::agy_input::{ClaimedInput, bound_row, restore_bound};
use crate::services::tui_o::writer::agy_delivery::unfinished;

async fn hold(mailbox: &ChannelMailboxHandle, front: Front, claim: Option<u64>) -> Attempt {
    mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            if claim.is_none_or(|number| owner.owns_claim(&front, number)) {
                owner.end_episode_for_turn(&front)?;
                owner.hold_front(&front)?;
            }
            Ok(())
        })
        .await
        .map_err(Failure::before_key)?;
    Err(Failure::veto(NoKey::new(
        Cause::TurnRunning,
        "acp_turn_running",
    )))
}

async fn hand_off(mailbox: &ChannelMailboxHandle, claim: &FrontClaim, followers: usize) -> Attempt {
    let (front, number) = (claim.front().clone(), claim.number());
    mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            Ok(owner.hand_off_claimed((&front, number), followers))
        })
        .await?
        .map_err(Failure::from)
}

pub(super) async fn wait_for_turn(
    shared: &Shared,
    mailbox: &ChannelMailboxHandle,
    channel: u64,
    front: &Front,
) -> Attempt {
    if shared.pg_pool.is_none() {
        return Ok(());
    }
    let open = match crate::config::runtime_root() {
        Some(root) => tokio::task::spawn_blocking(move || unfinished(&root, channel)).await,
        None => Ok(Ok(Vec::new())),
    };
    if matches!(open, Ok(Ok(turns)) if turns.is_empty())
        && active(channel).is_none()
        && mailbox.has_active_turn().await == Ok(false)
    {
        return Ok(());
    }
    hold(mailbox, front.clone(), None).await
}

impl OwnedInput for OwnerTurn {
    async fn settle(self, end: OwnedEnd) {
        let (front, number) = (self.front().clone(), self.claim.number());
        let followers = self.claim.followers().len();
        let result = match end {
            OwnedEnd::HandOff => hand_off(&self.mailbox, &self.claim, followers).await,
            OwnedEnd::NextTurn => hold(&self.mailbox, front, Some(number)).await,
            OwnedEnd::Deferred(reason) => Err(Failure::before_key(reason)),
            OwnedEnd::Cancelled => {
                let done = self.mailbox.v2_request(move |slot| {
                    let owner = slot.as_mut().ok_or("V2 not adopted")?;
                    Ok(owner.cancel_claimed_locally((&front, number), followers))
                });
                match done.await {
                    Ok(outcome) => outcome.map_err(Failure::from),
                    Err(error) => Err(error.into()),
                }
            }
            OwnedEnd::SetupFailed(reason) => {
                let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
                let entered = self.mailbox.v2_request(move |slot| {
                    let owner = slot.as_mut().ok_or("V2 not adopted")?;
                    owner.enter_retry_wait_claimed((&front, number), RetryCause::AcpSetup, now)
                });
                if let Err(error) = entered.await {
                    tracing::warn!(message_id = self.front().1.message_id, %error, "agy setup retry not recorded");
                }
                Err(Failure::veto(NoKey::new(Cause::AcpSetup, reason)))
            }
        };
        let _ = self.settled.send(result);
    }
}

pub(super) async fn imessage_claim(
    shared: &Shared,
    channel: ChannelId,
    original: &PendingQueueItem,
) -> Result<Option<ClaimedInput>, Failure> {
    let (channel, message) = (channel.get(), original.message_id);
    let row = bound_row(
        shared.pg_pool.as_ref(),
        &shared.provider,
        channel,
        message,
        true,
    )
    .await
    .map_err(|_| Failure::before_key("origin lookup failed"))?;
    let Some(row) = row else {
        return Ok(None);
    };
    restore_bound(
        &row,
        &shared.provider,
        (channel, message),
        original.author_id,
        &original.text,
    )
    .map(Some)
    .ok_or_else(|| Failure::before_key("agy iMessage binding or writer changed"))
}

#[cfg(test)]
impl OwnerTurn {
    pub(in crate::services::discord) async fn claimed_for_test(
        shared: &Shared,
        channel: ChannelId,
    ) -> (Self, tokio::sync::oneshot::Receiver<Attempt>) {
        let mailbox = shared.mailbox(channel);
        let front = mailbox
            .v2_request(|slot| {
                let owner = slot.as_mut().ok_or("V2 not adopted")?;
                let front = owner.front().ok_or("no front")?;
                owner.grant_front(&front)?;
                Ok(front)
            })
            .await
            .unwrap();
        let claim = claim_turn(&mailbox, front.1.message_id, &front);
        let claim = claim.await.ok().flatten().unwrap();
        let (settled, result) = tokio::sync::oneshot::channel();
        let turn = Self {
            mailbox,
            runtime: Some(shared.clone()),
            claim,
            settled,
            origin: InputOrigin::Discord,
            late: Default::default(),
            recovery: Default::default(),
            refusal: Default::default(),
        };
        (turn, result)
    }
}
