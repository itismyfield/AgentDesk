use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Weak};
use std::time::Duration;

use adk_failure_policy::{Disposition, Failure, RetryBudget, resolve};
use tokio::time::Instant;

use super::queue_io::input_owner::{
    drive::{self, Drive, Front},
    origin::InputOrigin,
};
use crate::services::discord::queue_io::{input_owner::ingress, retained_notice};
use crate::services::discord::turn_lease;
use crate::services::discord::{ChannelId, SharedData, session_transition::SessionTransitionLease};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::ChannelMailboxHandle;

#[path = "hold_bound/released_notice.rs"]
mod released_notice;
#[path = "hold_bound/witness.rs"]
mod witness;
pub(super) use released_notice::spawn_recovery as spawn_notice_recovery;

const BOUND: Duration = Duration::from_secs(180);
const LOOK: Duration = Duration::from_secs(2);
const RETRY: Duration = Duration::from_secs(30);
const RETRY_CAP: Duration = Duration::from_secs(600);

pub(super) struct Hold {
    mailbox: ChannelMailboxHandle,
    front: Front,
    since: Instant,
    runtime: Weak<SharedData>,
    provider: ProviderKind,
}

fn same_front(expected: &Front, current: &Front) -> bool {
    expected.0 == current.0
        && expected.1.message_id == current.1.message_id
        && expected.1.queued_generation == current.1.queued_generation
}

enum Notice {
    Unarmed,
    Pending(ingress::Hold, Instant),
    Sent,
}

pub(super) struct Clock {
    pub(super) hold: Arc<Hold>,
    notice: Notice,
    // None while the deadline task owns the observation window.
    due: Option<Instant>,
    declined: HashSet<&'static str>,
    waiting: bool,
}

impl Clock {
    fn next_due(&self) -> Option<Instant> {
        match self.notice {
            Notice::Pending(_, at) => Some(self.due.map_or(at, |due| due.min(at))),
            Notice::Unarmed | Notice::Sent => self.due,
        }
    }
}

fn clocks() -> MutexGuard<'static, HashMap<u64, Clock>> {
    static CLOCKS: LazyLock<Mutex<HashMap<u64, Clock>>> = LazyLock::new(Default::default);
    CLOCKS.lock().unwrap_or_else(|error| error.into_inner())
}

/// Keep the exact runtime with the normal drive's refusal without consulting a global registry.
pub(in crate::services::discord) fn attach(
    mut drive: Drive,
    runtime: Option<(Arc<SharedData>, ProviderKind)>,
) -> Arc<Drive> {
    if let Some((shared, provider)) = runtime
        .filter(|(_, provider)| matches!(provider, ProviderKind::Claude | ProviderKind::Codex))
    {
        drive::install_hold_bound(drive::HoldBoundHooks {
            sync_front,
            due,
            check: |drive| Box::pin(async move { check(&drive).await }),
        });
        let channel = drive.channel;
        let mailbox = drive.mailbox.clone();
        let handoff = drive.handoff;
        drive.handoff = Arc::new(move |front| {
            let (handoff, shared, provider, mailbox) = (
                handoff.clone(),
                shared.clone(),
                provider.clone(),
                mailbox.clone(),
            );
            Box::pin(async move {
                let result = handoff(front.clone()).await;
                if let Err(error) = &result {
                    record(&shared, provider, channel, mailbox, front, error.proof()).await;
                }
                result
            })
        });
    }
    Arc::new(drive)
}

async fn record(
    shared: &Arc<SharedData>,
    provider: ProviderKind,
    channel: u64,
    mailbox: ChannelMailboxHandle,
    front: Front,
    error: super::queue_io::input_owner::refusal::Refusal,
) {
    let since = Instant::now();
    let notice = ingress::owed_notice(shared, ChannelId::new(channel), error)
        .filter(|hold| !hold.waits_for_person());
    {
        let mut all = clocks();
        if let Some(clock) = all.get_mut(&channel).filter(|clock| {
            clock.hold.mailbox.same_actor(&mailbox) && same_front(&clock.hold.front, &front)
        }) {
            if matches!(clock.notice, Notice::Unarmed)
                && let Some(hold) = notice
            {
                clock.notice = Notice::Pending(hold, since + ingress::NOTICE_GRACE);
            }
            return;
        }
    }
    let expected = front.clone();
    let leads = mailbox
        .v2_request(move |slot| {
            let current = slot.as_ref().and_then(|owner| owner.front());
            Ok(current.is_some_and(|current| same_front(&expected, &current)))
        })
        .await;
    if leads != Ok(true) {
        return;
    }
    let context = match &front.0 {
        Some(ticket) => {
            mailbox
                .v2_admission_context(front.1.clone(), ticket.clone())
                .await
        }
        None => Ok(None),
    };
    if !context.is_ok_and(|context| InputOrigin::from_context(context.as_ref()).is_person())
        || !current_actor(shared, channel, &mailbox)
    {
        return;
    }
    clocks().insert(
        channel,
        Clock {
            notice: notice.map_or(Notice::Unarmed, |hold| {
                Notice::Pending(hold, since + ingress::NOTICE_GRACE)
            }),
            hold: Arc::new(Hold {
                mailbox,
                front,
                since,
                runtime: Arc::downgrade(shared),
                provider,
            }),
            due: Some(since + BOUND),
            declined: HashSet::new(),
            waiting: false,
        },
    );
}

pub(super) fn sync_front(channel: u64, mailbox: &ChannelMailboxHandle, front: Option<&Front>) {
    let mut all = clocks();
    if all.get(&channel).is_some_and(|clock| {
        clock.hold.mailbox.same_actor(mailbox)
            && !front.is_some_and(|front| same_front(&clock.hold.front, front))
    }) {
        all.remove(&channel);
    }
}

pub(super) fn with_drive_clock<T>(
    drive: &Drive,
    read: impl FnOnce(&Clock) -> Option<T>,
) -> Option<T> {
    let all = clocks();
    let clock = all.get(&drive.channel)?;
    clock
        .hold
        .mailbox
        .same_actor(&drive.mailbox)
        .then(|| read(clock))
        .flatten()
}

pub(super) fn due(drive: &Drive) -> Option<Instant> {
    with_drive_clock(drive, Clock::next_due)
}

fn current_actor(shared: &SharedData, channel: u64, mailbox: &ChannelMailboxHandle) -> bool {
    shared
        .mailbox_peek(ChannelId::new(channel))
        .is_some_and(|current| current.same_actor(mailbox))
}

pub(super) enum Decline {
    Retry(&'static str, Option<&'static str>),
    Reset(&'static str),
    NoLease,
}

use Decline::{NoLease, Reset, Retry};

pub(super) async fn check(drive: &Drive) {
    let channel = drive.channel;
    let (hold, notice) = {
        let mut all = clocks();
        let Some(clock) = all.get_mut(&channel) else {
            return;
        };
        let now = Instant::now();
        if !clock.hold.mailbox.same_actor(&drive.mailbox)
            || !clock.next_due().is_some_and(|due| due <= now)
        {
            return;
        }
        let notice = match clock.notice {
            Notice::Pending(hold, at) if at <= now => {
                clock.notice = Notice::Sent;
                Some(hold)
            }
            _ => {
                clock.due = None;
                None
            }
        };
        (clock.hold.clone(), notice)
    };
    let Some(shared) = hold.runtime.upgrade() else {
        finish(channel, &hold);
        return;
    };
    if let Some(notice) = notice {
        let (provider, id) = (&hold.provider, ChannelId::new(channel));
        ingress::handoff_held(&shared, provider, id, &hold.front, notice).await;
        return;
    }
    let elapsed = hold.since.elapsed();
    if resolve(
        Failure::Transient(RetryBudget::Time {
            elapsed,
            cap: RETRY_CAP,
        }),
        |alarm| {
            tracing::warn!(
                channel_id = channel,
                message_id = hold.front.1.message_id,
                held_ms = elapsed.as_millis() as u64,
                ?alarm,
                "input_hold_bound_retry_cap"
            )
        },
    ) == Disposition::Halt
    {
        return;
    }
    match release(&shared, channel, &hold).await {
        Ok((expected, witness, settlement)) => {
            finish(channel, &hold);
            tracing::warn!(
                channel_id = channel,
                message_id = hold.front.1.message_id,
                shape = "lease",
                turn_nonce = %expected.turn_nonce,
                held_ms = hold.since.elapsed().as_millis() as u64,
                witness,
                provider = hold.provider.as_str(),
                settlement,
                "input_hold_bound_released"
            );
        }
        Err(Retry(reason, waiting)) => {
            let (declined, post) = {
                let mut all = clocks();
                let Some(clock) = all
                    .get_mut(&channel)
                    .filter(|c| Arc::ptr_eq(&c.hold, &hold))
                else {
                    return;
                };
                clock.due = Some((Instant::now() + RETRY).min(hold.since + RETRY_CAP));
                (
                    clock.declined.insert(reason),
                    waiting.filter(|_| !clock.waiting),
                )
            };
            if declined {
                declined_event(channel, &hold, reason);
            }
            if let Some(reason) = post
                && waiting_notice(&shared, channel, &hold, reason).await
            {
                let mut all = clocks();
                if let Some(clock) = all
                    .get_mut(&channel)
                    .filter(|c| Arc::ptr_eq(&c.hold, &hold))
                {
                    clock.waiting = true;
                }
                tracing::info!(
                    channel_id = channel,
                    message_id = hold.front.1.message_id,
                    reason,
                    "input_hold_bound_waiting"
                );
            }
        }
        Err(Reset(reason)) => {
            finish(channel, &hold);
            declined_event(channel, &hold, reason);
        }
        Err(NoLease) => finish(channel, &hold),
    }
}

fn finish(channel: u64, hold: &Arc<Hold>) {
    let mut all = clocks();
    if all
        .get(&channel)
        .is_some_and(|c| Arc::ptr_eq(&c.hold, hold))
    {
        all.remove(&channel);
    }
}

fn declined_event(channel: u64, hold: &Hold, reason: &'static str) {
    tracing::info!(
        channel_id = channel,
        message_id = hold.front.1.message_id,
        reason,
        "input_hold_bound_declined"
    );
}

async fn waiting_notice(shared: &SharedData, channel: u64, hold: &Hold, reason: &str) -> bool {
    let Some(pool) = &shared.pg_pool else {
        return false;
    };
    let input = &hold.front.1;
    let waiting = match reason {
        "draft" => "화면 초안",
        "modal" => "모달",
        "running" => "작업 중",
        "unbound_message_identity" => "앞 턴의 메시지 식별자 없음",
        _ => "관측 실패",
    };
    match retained_notice::hold_bound(
        pool,
        hold.provider.as_str(),
        channel,
        input.message_id,
        &retained_notice::hold_bound_excerpt(&input.text),
        Some(waiting),
    )
    .await
    {
        Ok(_) => true,
        Err(error) => {
            tracing::warn!(channel_id = channel, message_id = input.message_id, %error, "hold bound notice enqueue failed");
            false
        }
    }
}

pub(super) enum HoldWitness<P> {
    Closed(P),
    Legacy(&'static str),
}

impl<P> HoldWitness<P> {
    fn kind(&self) -> &'static str {
        match self {
            Self::Closed(_) => "verified_closed_episode",
            Self::Legacy(host) => host,
        }
    }
}

async fn release(
    shared: &Arc<SharedData>,
    channel: u64,
    hold: &Arc<Hold>,
) -> Result<(turn_lease::LeaseIdentity, &'static str, &'static str), Decline> {
    let id = ChannelId::new(channel);
    release_with(
        shared, channel, hold,
        |expected| async move {
            match shared.collect_closed_episode_proof(&hold.provider, id).await {
                Ok(Some(proof)) => Ok(HoldWitness::Closed(proof)),
                Ok(None) => observe(shared, channel, &expected).await.map(HoldWitness::Legacy),
                Err(error) => {
                    tracing::debug!(channel_id = channel, %error, "closed episode observation held");
                    Err(Retry("closed_episode_unconfirmed", None))
                }
            }
        },
        |lease, proof| async move { proof.commit_under_transition(shared, &lease).await },
    ).await
}

pub(super) async fn release_with<'a, P, Read, Commit>(
    shared: &'a Arc<SharedData>,
    channel: u64,
    hold: &Arc<Hold>,
    read: impl Fn(turn_lease::LeaseIdentity) -> Read,
    commit: impl FnOnce(SessionTransitionLease<'a, SharedData>, P) -> Commit,
) -> Result<(turn_lease::LeaseIdentity, &'static str, &'static str), Decline>
where
    Read: Future<Output = Result<HoldWitness<P>, Decline>> + Send,
    Commit: Future<Output = bool> + Send,
{
    let id = ChannelId::new(channel);
    let readiness_since = gate(shared, channel, hold).await?;
    let expected = turn_lease::identity_for_hold_bound(shared, &hold.provider, id, &hold.mailbox)
        .await
        .map_err(identity_decline)?
        .ok_or(NoLease)?;
    check_readiness_hold(readiness_since, &expected)?;
    if expected.user_message_id == 0 {
        return Err(Retry(
            "unbound_message_identity",
            Some("unbound_message_identity"),
        ));
    }

    let mut sample = read(expected.clone()).await?;
    for _ in 1..3 {
        tokio::time::sleep(LOOK).await;
        check_sample(shared, hold, &expected).await?;
        let fresh = read(expected.clone()).await?;
        if fresh.kind() != sample.kind() {
            return Err(Retry("observation_unknown", Some("host_changed")));
        }
        sample = fresh;
    }

    let transition = SessionTransitionLease::try_acquire(shared.as_ref(), id)
        .map_err(|_| Retry("gate", None))?;
    check_sample(shared, hold, &expected).await?;
    match sample {
        HoldWitness::Closed(proof) => {
            if !commit(transition, proof).await {
                return Err(Retry("closed_episode_commit_refused", None));
            }
            Ok((expected, "herdr", "verified_closed_episode"))
        }
        HoldWitness::Legacy(host) => release_and_record(shared, hold, expected, host)
            .await
            .map(|(expected, host)| (expected, host, "operator_released")),
    }
}

async fn check_sample(
    shared: &Arc<SharedData>,
    hold: &Arc<Hold>,
    expected: &turn_lease::LeaseIdentity,
) -> Result<(), Decline> {
    let channel = expected.channel_id;
    check_readiness_hold(gate(shared, channel, hold).await?, expected)?;
    match turn_lease::identity_for_hold_bound(
        shared,
        &hold.provider,
        ChannelId::new(channel),
        &hold.mailbox,
    )
    .await
    {
        Ok(Some(current)) if current == *expected => Ok(()),
        Ok(_) => Err(Reset("lease_changed")),
        Err(error) => Err(identity_decline(error)),
    }
}

async fn release_and_record(
    shared: &Arc<SharedData>,
    hold: &Hold,
    expected: turn_lease::LeaseIdentity,
    host: &'static str,
) -> Result<(turn_lease::LeaseIdentity, &'static str), Decline> {
    let channel = expected.channel_id;
    let id = ChannelId::new(channel);
    let input = &hold.front.1;
    let storage_unavailable = |error| {
        tracing::warn!(channel_id = channel, message_id = input.message_id, %error, "hold bound notice preparation failed");
        Retry("notice_storage", None)
    };
    let notice = released_notice::Pending::stage(
        shared,
        &hold.provider,
        channel,
        input.message_id,
        &input.text,
    )
    .map_err(storage_unavailable)?;
    match turn_lease::release_for_hold_bound(
        shared,
        &hold.provider,
        id,
        &hold.mailbox,
        expected.clone(),
        notice.path(),
    )
    .await
    {
        Ok(true) => {
            notice.enqueue(shared, &hold.provider);
            Ok((expected, host))
        }
        Ok(false) => Err(Reset("lease_changed")),
        Err(error) => {
            tracing::info!(channel_id = channel, %error, "hold bound release declined");
            Err(Reset(if current_actor(shared, channel, &hold.mailbox) {
                "lease_changed"
            } else {
                "incarnation_replaced"
            }))
        }
    }
}

fn identity_decline(error: String) -> Decline {
    if error == "mailbox incarnation changed" {
        Reset("incarnation_replaced")
    } else if error.contains("observation unavailable") {
        Retry("observation_unknown", Some("identity_unread"))
    } else {
        Retry("gate", None)
    }
}

async fn observe(
    shared: &SharedData,
    channel: u64,
    expected: &turn_lease::LeaseIdentity,
) -> Result<&'static str, Decline> {
    match witness::observe(shared, channel, expected).await {
        witness::Observation::Idle(host) => Ok(host),
        witness::Observation::NotIdle(reason) => Err(Retry("not_idle", Some(reason))),
        witness::Observation::Unknown(reason) => Err(Retry("observation_unknown", Some(reason))),
    }
}

fn check_readiness_hold(
    readiness_since: Option<u64>,
    expected: &turn_lease::LeaseIdentity,
) -> Result<(), Decline> {
    // A deadline already armed before this turn belongs to the idle refusal path.
    if readiness_since.is_some_and(|at| at <= expected.started_at.timestamp_millis().max(0) as u64)
    {
        return Err(Retry("gate", None));
    }
    Ok(())
}

async fn gate(shared: &SharedData, channel: u64, hold: &Arc<Hold>) -> Result<Option<u64>, Decline> {
    if !current_actor(shared, channel, &hold.mailbox) {
        return Err(Reset("incarnation_replaced"));
    }
    // Echo custody joins the exclusions here when pending echoes gain their own deadline.
    if super::queue_io::input_owner::restart_gate::inflight(
        hold.provider.as_str(),
        &shared.token_hash,
        channel,
    ) || ingress::restart_held(shared, ChannelId::new(channel))
        || crate::services::discord::router::writer_boot_held(
            None,
            &hold.provider,
            channel,
            poise::serenity_prelude::MessageId::new(hold.front.1.message_id),
            || std::future::ready(false),
        )
        .await
    {
        return Err(Retry("gate", None));
    }
    let expected = hold.front.clone();
    let state = hold
        .mailbox
        .v2_request(move |slot| {
            let owner = slot.as_ref().ok_or("V2 not adopted")?;
            let front = owner.front().filter(|front| same_front(&expected, front));
            Ok(front.map(|front| {
                (
                    owner.retry_waiting(&front) || owner.handoff().is_some(),
                    owner.front_hold().map(|readiness| readiness.started_at_ms),
                )
            }))
        })
        .await
        .map_err(|_| Retry("gate", None))?;
    let Some((gated, readiness_since)) = state.filter(|_| {
        clocks()
            .get(&channel)
            .is_some_and(|clock| Arc::ptr_eq(&clock.hold, hold))
    }) else {
        return Err(Reset("attempted"));
    };
    if gated {
        return Err(Retry("gate", None));
    }
    Ok(readiness_since)
}
