use super::*;
use crate::domain::retry_wait::RetryCause;
use crate::services::agents::origin_metadata::metadata_receipt_origins;
use crate::services::agy_acp::recorded_steering::{SteeringOffer, active};
use crate::services::agy_acp::steering::{Custody, custody, release_reserved};
use crate::services::discord::queue_io::input_owner::origin::joins_acp_turn;
use crate::services::discord::router::message_handler::intake_turn::replay_start::{
    OwnedEnd, OwnedInput,
};
use crate::services::discord::router::message_handler::{busy_retry, input_payload};
use crate::services::discord::router::response_format::build_headless_trigger_context;
use crate::services::imsg_reply::agy_input::{ClaimedInput, bound_row, restore_bound};
use crate::services::tui_o::writer::agy_delivery::unfinished;

fn turn_running() -> Failure {
    Failure::veto(NoKey::new(Cause::TurnRunning, "acp_turn_running"))
}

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
    Err(turn_running())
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

async fn claim(mailbox: &ChannelMailboxHandle, front: &Front) -> Result<FrontClaim, Failure> {
    claim_turn(mailbox, front.1.message_id, front)
        .await?
        .ok_or_else(|| Failure::veto(NoKey::new(Cause::FrontChanged, "front_not_granted")))
}

pub(super) async fn settle_running(
    shared: &Shared,
    mailbox: &ChannelMailboxHandle,
    channel: ChannelId,
    front: &Front,
    kept: Option<&Value>,
) -> Result<Option<()>, Failure> {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Ok(None);
    };
    let (id, message) = (channel.get(), front.1.message_id);
    let wait = |claim| hold(mailbox, front.clone(), claim);
    match custody(pool, id, message).await {
        Ok(None) => {}
        Ok(Some(known)) => {
            let claim = claim(mailbox, front).await?;
            return match known {
                Custody::Confirmed => joined(shared, mailbox, channel, &claim).await,
                Custody::Reserved => unconfirmed(shared, mailbox, channel, &claim).await,
            }
            .map(Some);
        }
        Err(_) => return wait(None).await.map(Some),
    }
    let open = match crate::config::runtime_root() {
        Some(root) => tokio::task::spawn_blocking(move || unfinished(&root, id)).await,
        None => Ok(Ok(Vec::new())),
    };
    let Ok(Ok(open)) = open else {
        return wait(None).await.map(Some);
    };
    let seat = active(id);
    if open.is_empty() && seat.is_none() && mailbox.has_active_turn().await == Ok(false) {
        return Ok(None);
    }
    let own = open.iter().any(|turn| turn.lease.key.id.get() == message);
    let Some(seat) = seat.filter(|_| {
        !own && !shared.restart.input_grants.stopped() && joins_acp_turn(&front.1, kept)
    }) else {
        return wait(None).await.map(Some);
    };
    let imessage = InputOrigin::from_context(kept) == InputOrigin::Imessage;
    match imessage_claim(shared, channel, &front.1).await {
        Ok(claim) if claim.is_some() || !imessage => {}
        _ => return wait(None).await.map(Some),
    }
    let Some(body) = body(shared, channel, front, kept).await else {
        return wait(None).await.map(Some);
    };
    let claim = claim(mailbox, front).await?;
    let origins: Vec<_> =
        metadata_receipt_origins(kept.and_then(|context| context.get("metadata"))).collect();
    let offer = seat.offer(pool, &shared.token_hash, message, body, &origins);
    match offer.await {
        SteeringOffer::Joined => joined(shared, mailbox, channel, &claim).await,
        SteeringOffer::Queue | SteeringOffer::Held => wait(Some(claim.number())).await,
        SteeringOffer::Unconfirmed => unconfirmed(shared, mailbox, channel, &claim).await,
    }
    .map(Some)
}

async fn note(shared: &Shared, channel: ChannelId, front: &Front, result: &Attempt) {
    let originals = std::slice::from_ref(&front.1);
    busy_retry::note_busy_result(shared, &shared.provider, channel, originals, &[], result).await;
}

async fn joined(
    shared: &Shared,
    mailbox: &ChannelMailboxHandle,
    channel: ChannelId,
    claim: &FrontClaim,
) -> Attempt {
    let settled = hand_off(mailbox, claim, 0).await;
    let message = MessageId::new(claim.front().1.message_id);
    crate::services::discord::inject_disposition::record_observed(
        &shared.provider,
        channel,
        message,
    )
    .await;
    note(shared, channel, claim.front(), &Ok(())).await;
    settled
}

async fn unconfirmed(
    shared: &Shared,
    mailbox: &ChannelMailboxHandle,
    channel: ChannelId,
    claim: &FrontClaim,
) -> Attempt {
    const REASON: &str = "acp_steering_unconfirmed";
    let (front, number) = (claim.front().clone(), claim.number());
    mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            Ok(owner.retain_claimed_unconfirmed((&front, number), REASON))
        })
        .await?
        .map_err(Failure::from)?;
    if let Some(pool) = shared.pg_pool.as_ref()
        && let Err(error) = release_reserved(pool, channel.get(), claim.front().1.message_id).await
    {
        tracing::warn!(channel_id = channel.get(), %error, "kept agy steering row not released");
    }
    let result = Err(REASON.into());
    note(shared, channel, claim.front(), &result).await;
    result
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

fn trigger(context: &Value) -> Option<String> {
    let mut metadata = Some(context["metadata"].clone());
    if let Some(Value::Object(fields)) = metadata.as_mut() {
        fields.remove("human_input");
    }
    let metadata = metadata.filter(|value| value.as_object().is_none_or(|f| !f.is_empty()));
    build_headless_trigger_context(context["source"].as_str(), metadata.as_ref())
}

async fn body(
    shared: &Shared,
    channel: ChannelId,
    front: &Front,
    kept: Option<&Value>,
) -> Option<String> {
    let author = front.1.author_id;
    let mut item = front.1.clone();
    let (source, author, name) = match kept {
        Some(context) => {
            let imessage = InputOrigin::from_context(kept) == InputOrigin::Imessage;
            if !imessage {
                item.reply_context = trigger(context);
                item.text = decision_drain::turn_input(&item.text);
            }
            (
                if imessage { "imessage" } else { "http_start" },
                context["request_owner"].as_u64().unwrap_or(author),
                context["request_owner_name"].as_str()?.to_owned(),
            )
        }
        None => {
            let http = shared.serenity_http_or_token_fallback()?;
            let name = crate::services::discord::queue_dispatch::kickoff::queued_owner_name;
            ("discord", author, name(&http, author.into()).await)
        }
    };
    let body = input_payload::busy_body(channel.get(), &item, shared.pg_pool.as_ref())
        .await
        .ok()?;
    Some(input_payload::steering_frame(source, author, &name, &body))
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
        let claim = claim(&mailbox, &front).await.ok().unwrap();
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
