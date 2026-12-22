//! A mapped Claude Legacy front closes its old pane before the ordinary idle launch claims it.
#![cfg(unix)]
use super::drive::Front;
use super::refusal::{Cause, Failure, NoKey};
use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
use crate::services::claude::session_handoff::{
    EarlierExecution, LegacyTmux, Liveness, pinned_tmux,
};
use crate::services::claude_tui::host_input::busy::{self, BusyObservation, BusyState};
use crate::services::provider::ProviderKind;
use crate::services::turn_host::{HerdrTurnPlan, TurnHost};
use crate::services::turn_orchestrator::{ChannelMailboxHandle, HandoffHeld as Held};
use std::collections::HashSet;
use std::sync::{Arc, LazyLock, Mutex};
type Shared = Arc<crate::services::discord::SharedData>;
type Channel = poise::serenity_prelude::ChannelId;
static WAITING: LazyLock<Mutex<HashSet<(u64, String)>>> = LazyLock::new(Default::default);
struct Waiting((u64, String));
impl Drop for Waiting {
    fn drop(&mut self) {
        WAITING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}
pub const HELD: &str = "NotSent(\"claude_handoff_held\")";

/// What a front's turn runs under, as the context kept with it tells.
pub enum Start<'a> {
    /// A person's input, which runs in the channel's own session and alone opens a handoff.
    Person(Option<&'a serde_json::Value>),
    /// A routine, scheduled or HTTP start; its kept context names the session it runs under.
    Kept(&'a serde_json::Value),
}
/// A kept start's session against the journal's.
#[derive(Clone, Copy, PartialEq)]
enum Target {
    Same,
    Other,
    Unresolved,
}

pub async fn prepare(
    shared: Option<&Shared>,
    mailbox: &ChannelMailboxHandle,
    provider: &ProviderKind,
    channel: u64,
    front: &Front,
    start: Start<'_>,
) -> Result<bool, Failure> {
    let Some(shared) = shared.filter(|_| *provider == ProviderKind::Claude) else {
        return Ok(false);
    };
    let journal = mailbox
        .v2_request(|slot| Ok(slot.as_ref().and_then(|owner| owner.handoff())))
        .await?;
    // Only a person's input opens a handoff; any other front is judged under one that stands.
    let (person, context) = match start {
        Start::Person(context) => (true, context),
        Start::Kept(_) => (false, None),
    };
    if journal.is_none() && !person {
        return Ok(false);
    }
    let channel = Channel::new(channel);
    let left = journal.as_ref().filter(|_| left_herdr(channel.get()));
    if let Some(id) = left.map(|j| j.id.clone())
        && abandon(mailbox, id).await?
    {
        tracing::info!(
            channel_id = channel.get(),
            "handoff journal dropped: channel left Herdr"
        );
        return Ok(false);
    }
    let target = match (&journal, start) {
        (Some(journal), Start::Kept(context)) => {
            target(shared, channel, context, &journal.session_key).await
        }
        _ => Target::Same,
    };
    // An ended journal owes a front of another session nothing: it is finished before that front
    // waits on the deadline or the host of a session it does not run under.
    if let Some(journal) = &journal
        && journal.ended
        && target == Target::Other
        && finish(mailbox, &journal.id).await?
    {
        return Ok(false);
    }
    if let Some(journal) = &journal
        && journal.retry_after_ms > retry_now_ms(channel)
    {
        return hold(
            shared,
            mailbox,
            channel,
            front,
            &journal.id,
            journal.failures,
        )
        .await;
    }
    if let Some(journal) = left {
        return spend(shared, mailbox, channel, front, &journal.id, Held::Left).await;
    }
    let refused = journal.as_ref().map(|journal| journal.id.clone());
    let judged = judge(shared, provider, channel, journal.is_some(), context).await;
    let (key, host) = match judged {
        Ok(Some(target)) => target,
        Ok(None) => return Ok(false),
        Err(_) => return refuse(shared, mailbox, channel, front, refused).await,
    };
    let TurnHost::Herdr(plan) = host else {
        return match refused {
            Some(id) => spend(shared, mailbox, channel, front, &id, Held::Refused).await,
            None => Ok(false),
        };
    };
    if let Some(record) = plan.row.as_ref().and_then(|row| match &row.record {
        HostedRecord::Known(record) if record.state == HostedState::Bound => Some(record),
        _ => None,
    }) {
        let Some(journal) = journal else {
            return Ok(false);
        };
        // A Bound row completes the ended journal that names it; no other journal passes it.
        let named = journal.ended && journal.logical == record.owner.logical_key;
        if named && (finish(mailbox, &journal.id).await? || target == Target::Same) {
            return Ok(false);
        }
        return spend(shared, mailbox, channel, front, &journal.id, Held::Refused).await;
    }
    if plan.child_fresh(channel.get()) {
        return match refused {
            Some(id) => spend(shared, mailbox, channel, front, &id, Held::Refused).await,
            None => Ok(false),
        };
    }
    if journal.is_none()
        && !matches!(
            plan.row.as_ref().map(|row| &row.record),
            Some(HostedRecord::Legacy) | None
        )
    {
        return Ok(false);
    }
    let identity = crate::services::discord::session_identity::SessionIdentity::parse(&key);
    let Some(logical) = identity.map(|identity| identity.tmux_name) else {
        return refuse(shared, mailbox, channel, front, refused).await;
    };
    if let Some(journal) = &journal
        && (journal.logical != logical || journal.session_key != key)
    {
        return spend(shared, mailbox, channel, front, &journal.id, Held::Refused).await;
    }
    let journal = match journal.filter(|_| !person) {
        Some(journal) => journal,
        None => {
            let (begin, name, stored_key) = (front.clone(), logical.clone(), key.clone());
            let begun = mailbox.v2_request(move |slot| {
                slot.as_mut()
                    .ok_or("owner missing")?
                    .begin_handoff(&begin, name, stored_key)
            });
            begun.await?
        }
    };
    let transition = shared
        .session_transition_locks
        .lock(channel)
        .try_lock_owned();
    let Ok(transition) = transition else {
        return hold(
            shared,
            mailbox,
            channel,
            front,
            &journal.id,
            journal.failures,
        )
        .await;
    };
    let ended = if journal.ended {
        true
    } else {
        let pin = journal.pin.clone();
        let pin = pin.map(serde_json::from_value::<pinned_tmux::Pin>);
        let Ok(pin) = pin.transpose() else {
            return spend(shared, mailbox, channel, front, &journal.id, Held::Refused).await;
        };
        let (actor, original, id) = (mailbox.clone(), front.clone(), journal.id.clone());
        let authorize = move |pin| {
            let (actor, original, id) = (actor.clone(), original.clone(), id.clone());
            async move {
                let pin = serde_json::to_value(pin).map_err(|e| e.to_string())?;
                actor
                    .v2_request(move |slot| {
                        slot.as_mut()
                            .ok_or("owner missing")?
                            .handoff_pin(&id, &original, pin)
                    })
                    .await
            }
        };
        let result = close_legacy(channel.get(), &logical, pin.as_ref(), authorize).await;
        match result {
            Ok(()) => {
                let id = journal.id.clone();
                mailbox
                    .v2_request(move |slot| {
                        slot.as_mut().ok_or("owner missing")?.handoff_ended(&id)
                    })
                    .await?
            }
            Err(error) => {
                tracing::info!(channel_id=channel.get(), %error, "Claude handoff retains custody while closing old pane");
                let (id, failures, acked) =
                    count(mailbox, channel, front, &journal.id, Held::Close).await?;
                let noticed = notice(shared, mailbox, channel, (&id, failures, acked));
                let limit = std::time::Duration::from_secs(5);
                if tokio::time::timeout(limit, noticed).await.is_err() {
                    tracing::warn!(channel_id = channel.get(), "handoff retry notice timed out");
                }
                return hold(shared, mailbox, channel, front, &id, failures).await;
            }
        }
    };
    drop(transition);
    let waited = journal.failures.saturating_add(1);
    if !ended {
        return hold(shared, mailbox, channel, front, &journal.id, waited).await;
    }
    // The old pane ended: a front of another session finishes the journal and takes its own path.
    match target {
        Target::Same => {}
        Target::Other if finish(mailbox, &journal.id).await? => return Ok(false),
        _ => return spend(shared, mailbox, channel, front, &journal.id, Held::Refused).await,
    }
    Ok(true)
}

/// Whether a kept start runs under the session `journal_key` names, read as its turn builds it.
async fn target(
    shared: &Shared,
    channel: Channel,
    context: &serde_json::Value,
    journal_key: &str,
) -> Target {
    let key = shared.router_ports.owner_start_session_key;
    match key(shared, channel, context).await {
        None => Target::Unresolved,
        Some(key) if key == journal_key => Target::Same,
        Some(_) => Target::Other,
    }
}
/// Drops the journal once its original is no longer queued; whether none is left to refuse the
/// front's reserve.
async fn finish(mailbox: &ChannelMailboxHandle, id: &str) -> Result<bool, String> {
    let id = id.to_string();
    mailbox
        .v2_request(move |slot| slot.as_mut().ok_or("owner missing")?.finish_handoff(&id))
        .await
}

async fn judge(
    shared: &Shared,
    provider: &ProviderKind,
    channel: Channel,
    continuing: bool,
    context: Option<&serde_json::Value>,
) -> Result<Option<(String, TurnHost)>, String> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(target) = hook_tests::judged(channel.get()) {
        return Ok(Some(target));
    }
    if !continuing
        && (!crate::services::turn_host::herdr_turn_switched_on()
            || !crate::services::session_host::thread_host::legacy_handoff_target(channel.get()))
    {
        return Ok(None);
    }
    let current =
        crate::services::discord::adk_session::turn_session_key(shared, channel, provider).await;
    let key = match (current, context) {
        (None, Some(context)) => {
            (shared.router_ports.owner_start_session_key)(shared, channel, context).await
        }
        (current, _) => current,
    }
    .ok_or(HELD)?;
    let host = crate::services::turn_host::for_turn(
        shared.pg_pool.as_ref(),
        provider,
        channel.get(),
        Some(&key),
    )
    .await;
    Ok(Some((key, host)))
}
/// Whether host policy no longer routes the channel to Herdr, so a journal has no handoff target.
fn left_herdr(channel: u64) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if hook_tests::judged(channel).is_some() {
        return false;
    }
    crate::services::session_host::thread_host::left_herdr(channel)
}
async fn abandon(mailbox: &ChannelMailboxHandle, id: String) -> Result<bool, String> {
    mailbox
        .v2_request(move |slot| slot.as_mut().ok_or("owner missing")?.abandon_handoff(&id))
        .await
}
async fn close_legacy<F, Fut>(
    channel: u64,
    logical: &str,
    pin: Option<&pinned_tmux::Pin>,
    mut authorize: F,
) -> Result<(), String>
where
    F: FnMut(pinned_tmux::Pin) -> Fut,
    Fut: std::future::Future<Output = Result<bool, String>>,
{
    #[cfg(any(test, feature = "test-support"))]
    if let Some(result) = hook_tests::close_result(channel) {
        return result;
    }
    match LegacyTmux(logical).liveness() {
        Liveness::Ended if pin.is_none() => Ok(()),
        _ => pinned_tmux::end("claude", logical, channel, pin, |pin, _| authorize(pin)).await,
    }
}

fn front_tag(front: &Front) -> String {
    format!("front:{}:{}", front.1.message_id, front.1.queued_generation)
}

pub fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

pub fn retry_now_ms(channel: Channel) -> u64 {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(now) = super::drive::test_clock::handoff_now(channel.get()) {
        return now;
    }
    let _ = channel;
    now_ms()
}

/// Retry only after wrapper row and token cleanup; unrelated wakes still check the durable deadline.
pub async fn retry_start(shared: &Shared, channel: Channel) -> Result<bool, String> {
    let journal = shared
        .mailbox(channel)
        .v2_request(|slot| Ok(slot.as_ref().and_then(|owner| owner.handoff())))
        .await?;
    if let Some(journal) = journal.filter(|j| j.retry_after_ms > 0) {
        if journal.retry_after_ms <= retry_now_ms(channel) {
            recover(shared.clone(), channel);
            return Ok(false);
        }
        schedule(shared.clone(), channel, journal.id, journal.failures);
        return Ok(true);
    }
    Ok(false)
}

async fn hold(
    shared: &Shared,
    mailbox: &ChannelMailboxHandle,
    channel: Channel,
    front: &Front,
    id: &str,
    failures: u32,
) -> Result<bool, Failure> {
    let original = front.clone();
    mailbox
        .v2_request(move |slot| slot.as_mut().ok_or("owner missing")?.hold_front(&original))
        .await?;
    schedule(shared.clone(), channel, id.to_string(), failures);
    Err(held_refusal())
}
/// Counts one hold of `front` under the journal and returns its id, count and notice state; the
/// hold that spends the budget retains the front as a visible start failure and ends this look.
async fn count(
    mailbox: &ChannelMailboxHandle,
    channel: Channel,
    front: &Front,
    id: &str,
    how: Held,
) -> Result<(String, u32, bool), Failure> {
    let (original, journal) = (front.clone(), id.to_string());
    let held = mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("owner missing")?;
        let held = owner.handoff_held(&original, &journal, how)?;
        Ok(held.map(|held| (held.id, held.failures, held.notice_acked)))
    });
    held.await?.ok_or_else(|| retained(channel, front))
}
fn retained(channel: Channel, front: &Front) -> Failure {
    tracing::warn!(
        channel_id = channel.get(),
        front_id = front.1.message_id,
        "handoff hold budget spent; front retained"
    );
    Failure::start_failed()
}
/// A hold no later look of this journal clears by itself: counted and backed off.
async fn spend(
    shared: &Shared,
    mailbox: &ChannelMailboxHandle,
    channel: Channel,
    front: &Front,
    id: &str,
    how: Held,
) -> Result<bool, Failure> {
    let (id, failures, _) = count(mailbox, channel, front, id, how).await?;
    schedule(shared.clone(), channel, id, failures);
    Err(held_refusal())
}
/// A front whose host cannot be judged: under a journal it spends that budget, and with none
/// the ordinary start budget of one retry.
async fn refuse(
    shared: &Shared,
    mailbox: &ChannelMailboxHandle,
    channel: Channel,
    front: &Front,
    journal: Option<String>,
) -> Result<bool, Failure> {
    if let Some(id) = journal {
        return spend(shared, mailbox, channel, front, &id, Held::Refused).await;
    }
    let original = front.clone();
    let held = mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("owner missing")?;
        owner.unjudged_held(&original)
    });
    if held.await? {
        return Err(retained(channel, front));
    }
    schedule(shared.clone(), channel, front_tag(front), 1);
    Err(held_refusal())
}
fn held_refusal() -> Failure {
    Failure::veto(NoKey::new(Cause::ClaudeHandoffHeld, "claude_handoff_held"))
}

pub fn schedule(shared: Shared, channel: Channel, id: String, failures: u32) {
    arm(shared, channel, id, failures, 0, || None);
}

/// The timer's consecutive mailbox failure budget, separate from the journal's retry budget.
const LOOKUP_CAP: u32 = 5;
/// One mailbox turn of a handoff timer; a test fault stands in for an unreachable mailbox.
async fn look<T>(
    fault: Option<String>,
    turn: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    match fault {
        Some(error) => Err(error),
        None => turn.await,
    }
}
/// Counts one failed look after `lookups` consecutive ones; the cap-th stops the timer with one
/// WARN and no further look.
fn failed(channel: Channel, error: &str, lookups: u32) -> Option<u32> {
    let lookups = lookups.saturating_add(1);
    if lookups < LOOKUP_CAP {
        return Some(lookups);
    }
    tracing::warn!(
        channel_id = channel.get(),
        %error,
        lookup_failures = lookups,
        "handoff retry timer stopped: mailbox lookup failures reached cap"
    );
    None
}
/// `lookups` counts every mailbox look of this key in a row that failed; any answered look resets
/// it. The key is held while the timer sleeps and released before its wake look.
fn arm(
    shared: Shared,
    channel: Channel,
    id: String,
    failures: u32,
    lookups: u32,
    mut lookup_fault: impl FnMut() -> Option<String> + Send + 'static,
) {
    let key = (channel.get(), id.clone());
    if !WAITING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key.clone())
    {
        return;
    }
    let waiting = Waiting(key.clone());
    tokio::spawn(async move {
        let checked = id.clone();
        let deadline = look(
            lookup_fault(),
            shared.mailbox(channel).v2_request(move |slot| {
                Ok(slot
                    .as_ref()
                    .and_then(|owner| owner.handoff())
                    .filter(|j| j.id == checked)
                    .map(|j| j.retry_after_ms))
            }),
        )
        .await;
        // No journal of this id is no deadline, not an absence: a front key has none.
        let (deadline, lookups) = match deadline {
            Ok(at) => (at.filter(|at| *at > 0), 0),
            Err(error) => match failed(channel, &error, lookups) {
                Some(lookups) => (None, lookups),
                None => return,
            },
        };
        // A later hold must not reuse an expired launch deadline as a zero-delay retry.
        let now = retry_now_ms(channel);
        let delay = deadline
            .filter(|at| *at > now)
            .map_or(1_000u64 << failures.min(5), |at| at - now);
        if !wait_retry(channel, now, delay).await {
            return;
        }
        // The key is released before the look, so a cap or a vanished journal ends the timer
        // while later inputs and recoveries can arm it again.
        drop(waiting);
        let checked = id.clone();
        let live = look(
            lookup_fault(),
            shared.mailbox(channel).v2_request(move |slot| {
                Ok(slot.as_ref().and_then(|owner| {
                    owner
                        .handoff()
                        .filter(|j| j.id == checked)
                        .map(|j| j.retry_after_ms)
                        .or_else(|| {
                            owner
                                .front()
                                .filter(|front| front_tag(front) == checked)
                                .map(|_| 0)
                        })
                }))
            }),
        )
        .await;
        match live {
            Ok(Some(at)) if at > retry_now_ms(channel) => {
                arm(shared, channel, id, failures, 0, lookup_fault)
            }
            Ok(Some(_)) => {
                recover(shared.clone(), channel);
                (shared.router_ports.owner_wake)(&shared, channel);
            }
            Err(error) => {
                if let Some(lookups) = failed(channel, &error, lookups) {
                    arm(
                        shared,
                        channel,
                        id,
                        failures.saturating_add(1),
                        lookups,
                        lookup_fault,
                    );
                }
            }
            Ok(None) => tracing::debug!(
                channel_id = channel.get(),
                "handoff retry timer cleared: journal and front gone"
            ),
        }
    });
}

async fn wait_retry(channel: Channel, now: u64, delay: u64) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(wait) =
        super::drive::test_clock::handoff_wait(channel.get(), now.saturating_add(delay))
    {
        return wait.await;
    }
    let _ = (channel, now);
    tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
    true
}

async fn notice(
    shared: &Shared,
    mailbox: &ChannelMailboxHandle,
    channel: Channel,
    (id, failures, acked): (&str, u32, bool),
) {
    if failures < 2 || acked {
        return;
    }
    let Some(pool) = shared.pg_pool.as_ref() else {
        return;
    };
    use crate::services::message_outbox::{
        LIFECYCLE_NOTIFIER_SOURCE, OutboxEnqueueError, OutboxMessage,
        enqueue_outbox_pg_returning_id_with_persistent_dedupe,
    };
    let key = format!("claude_handoff:{id}:retry");
    let reason_code = "lifecycle.handoff_retry";
    let result = enqueue_outbox_pg_returning_id_with_persistent_dedupe(pool, OutboxMessage {
        target: &format!("channel:{}", channel.get()), content: "이전 세션 종료 재시도 중입니다. 입력은 보관 중이며 전환 뒤 자동으로 전달합니다.", bot: "claude", source: LIFECYCLE_NOTIFIER_SOURCE,
        reason_code: Some(reason_code), session_key: Some(&key),
    }).await;
    if let Err(error) = result {
        let error_kind = match error {
            OutboxEnqueueError::SourceNotAllowed { .. } => "source_not_allowed",
            OutboxEnqueueError::Database(_) => "database",
        };
        tracing::warn!(
            channel_id = channel.get(),
            reason_code,
            error_kind,
            "handoff retry notice enqueue failed"
        );
        return;
    }
    let id = id.to_string();
    if let Err(error) = mailbox
        .v2_request(move |slot| {
            slot.as_mut()
                .ok_or("owner missing")?
                .handoff_notice_acked(&id)
        })
        .await
    {
        tracing::warn!(%error, "handoff notice acknowledgment pending");
    }
}

/// An input-free journal still selects an actor at boot; a Bound row closes its remaining work.
pub fn recover(shared: Shared, channel: Channel) {
    tokio::spawn(async move {
        let mailbox = shared.mailbox(channel);
        let journal = mailbox
            .v2_request(|slot| Ok(slot.as_ref().and_then(|owner| owner.handoff())))
            .await;
        let Ok(Some(journal)) = journal else {
            return;
        };
        if left_herdr(channel.get()) && abandon(&mailbox, journal.id.clone()).await == Ok(true) {
            return;
        }
        let host = judge(&shared, &ProviderKind::Claude, channel, true, None).await;
        if let Ok(Some((_, TurnHost::Herdr(plan)))) = host
            && journal.ended
            && plan.row.as_ref().is_some_and(|row| matches!(&row.record, HostedRecord::Known(record) if record.state == HostedState::Bound && record.owner.logical_key == journal.logical)) {
            let id = journal.id;
            if let Err(error) = mailbox.v2_request(move |slot| slot.as_mut().ok_or("owner missing")?.finish_handoff(&id)).await { tracing::warn!(%error,"handoff completion journal held"); }
            #[cfg(any(test, feature = "test-support"))]
            hook_tests::finished(channel.get());
        } else if journal.ended || journal.retry_after_ms > retry_now_ms(channel) {
            // An unended journal with no deadline pending waits for an input, never for a timer.
            schedule(shared, channel, journal.id, journal.failures);
        }
    });
}

/// A Bound Herdr row's gated pane, physical writer and attempt target.
pub fn bound_herdr(
    plan: &HerdrTurnPlan,
) -> Option<(
    crate::services::session_host::HerdrTarget,
    String,
    serde_json::Value,
)> {
    let HostedRecord::Known(record) = &plan.row.as_ref()?.record else {
        return None;
    };
    let at = record
        .location
        .as_ref()
        .filter(|_| record.state == HostedState::Bound)?;
    let pane = crate::services::session_host::herdr_endpoints().target(record)?;
    let target = serde_json::json!({"host":"herdr","owner":record.owner.logical_key,"root":at.socket_addr,"execution_nonce":record.execution_nonce});
    Some((pane, format!("{}#{}", at.socket_addr, at.pane_id), target))
}

/// Observes the supplied host without resolving a replacement execution.
pub fn observe_busy(
    channel: u64,
    logical: &str,
    host: &TurnHost,
    token_hash: &str,
) -> BusyObservation {
    let plan = match host {
        TurnHost::Tmux => return BusyObservation::only(BusyState::Legacy),
        TurnHost::Herdr(plan) => plan,
        // Lifecycle refusals and returns keep the existing driver's recovery policy.
        TurnHost::StreamJson | TurnHost::Return(_) | TurnHost::Refused(_) => {
            return BusyObservation::only(BusyState::Idle);
        }
    };
    let Some(row) = plan.row.as_ref() else {
        return BusyObservation::only(BusyState::Idle);
    };
    let record = match &row.record {
        HostedRecord::Unknown(_) => return BusyObservation::only(BusyState::Held),
        HostedRecord::Known(record) if record.state == HostedState::Bound => record,
        _ => return BusyObservation::only(BusyState::Idle),
    };
    let runtime_root = crate::config::runtime_root();
    if token_hash.is_empty()
        || record.owner.discord_token_hash != token_hash
        || record.owner.owner_node != plan.endpoint.execution_node
        || runtime_root.as_deref() != Some(std::path::Path::new(&record.owner.runtime_root))
        || record.owner.provider != "claude"
        || record.owner.logical_key != logical
        || record.owner.channel_id != channel.to_string()
    {
        return BusyObservation::only(BusyState::Held);
    }
    let Some(target) = bound_herdr(plan) else {
        return BusyObservation::only(BusyState::Held);
    };
    busy::observe_herdr(
        (channel, logical, &record.execution_nonce),
        target,
        busy_output_ready,
    )
}

fn busy_output_ready(channel: u64) -> bool {
    crate::services::tui_o::cutover::peek_o_owns_tui_output_for_channel(
        channel,
        Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui),
    ) == Ok(true)
        && crate::services::tui_o::writer::host::channel_accepts(channel)
}

#[cfg(any(test, feature = "test-support"))]
#[path = "claude_handoff_hook_test_support.rs"]
pub mod hook_tests;

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    pub use super::hook_tests::{force_host, herdr_host};
}
