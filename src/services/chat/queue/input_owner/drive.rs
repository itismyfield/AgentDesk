use std::collections::HashMap;
use std::future::{Future, pending};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep_until};

use super::hold_once;
use super::origin::{joins_text, steerable};
use super::refusal::{Attempt, Cause, Refusal};
use crate::logging::observation::{Change, Observations};
use crate::services::chat::grant_fence::GrantFence;
use crate::services::chat::pg_wakeup;
use crate::services::turn_orchestrator::queued_head::v2::DriveState;
use crate::services::turn_orchestrator::queued_head::v2_types::{DriveBlock, FrontState};
use crate::services::turn_orchestrator::{ChannelMailboxHandle, PendingQueueItem};
use adk_failure_policy::{Alarm, Disposition, Failure, RetryBudget, resolve};
use adk_runtime::services::observability::ops_alerts;

pub type Front = (Option<String>, PendingQueueItem);
pub struct FrontClaim(Front, Vec<PendingQueueItem>, u64);

impl FrontClaim {
    pub fn front(&self) -> &Front {
        &self.0
    }

    pub fn followers(&self) -> &[PendingQueueItem] {
        &self.1
    }

    pub fn number(&self) -> u64 {
        self.2
    }
}

pub async fn claim_turn(
    mailbox: &ChannelMailboxHandle,
    message: u64,
    front: &Front,
) -> Result<Option<FrontClaim>, String> {
    let front = front.clone();
    let claimed = mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("V2 not adopted")?;
        let claimed = owner.claim_turn(message, &front);
        Ok(claimed.map(|front| {
            FrontClaim(
                front,
                if cfg!(windows) {
                    Vec::new()
                } else {
                    owner.followers()
                },
                owner.claim_number(),
            )
        }))
    });
    claimed.await
}

pub type Handoff =
    Arc<dyn Fn(Front) -> Pin<Box<dyn Future<Output = Attempt> + Send>> + Send + Sync>;

pub type Settled = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

pub struct Drive {
    pub shutdown: Option<GrantFence>,
    pub mailbox: ChannelMailboxHandle,
    pub channel: u64,
    pub handoff: Handoff,
    pub settled: Option<Settled>,
    pub notice: Option<super::delay_notice::DelayNotice>,
}

impl Drive {
    pub(super) async fn state(&self, notices: bool) -> Option<DriveState> {
        self.mailbox
            .v2_request(move |slot| Ok(slot.as_ref().and_then(|owner| owner.drive_state(notices))))
            .await
            .ok()
            .flatten()
    }
}

const TICK_RETRY_MS: u64 = 5_000;
const TICK_FAILURE_CAP: u32 = 12;

fn staged(drive: &Drive) -> bool {
    crate::services::claude_tui::owner_input::pre_key_hold_enabled(drive.channel)
}

pub(crate) fn wall_ms(channel: u64) -> u64 {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(now) = test_clock::now(channel) {
        return now;
    }
    let _ = channel;
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

#[derive(Default)]
struct Lane {
    request: Mutex<Option<Request>>,
    changed: Notify,
    passing: AtomicBool,
    steering: tokio::sync::Mutex<()>,
}

struct Request {
    drive: Arc<Drive>,
    pass: Option<Pass>,
    arm: bool,
    changed: bool,
}

impl Lane {
    fn request(&self) -> std::sync::MutexGuard<'_, Option<Request>> {
        self.request
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }
}

type Lanes = Mutex<HashMap<(u64, usize), Weak<Lane>>>;
static LANES: LazyLock<Lanes> = LazyLock::new(Default::default);
fn lane(channel: u64, mailbox: &ChannelMailboxHandle) -> Arc<Lane> {
    lane_for(
        &LANES,
        (channel, Arc::as_ptr(mailbox.recovery_done()) as usize),
    )
}

pub(super) fn lane_for<K: Eq + std::hash::Hash, T: Default>(
    lanes: &Mutex<HashMap<K, Weak<T>>>,
    key: K,
) -> Arc<T> {
    let mut lanes = lanes.lock().unwrap_or_else(|error| error.into_inner());
    lanes.retain(|_, lane| lane.strong_count() > 0);
    if let Some(lane) = lanes.get(&key).and_then(Weak::upgrade) {
        return lane;
    }
    let lane = Arc::new(T::default());
    lanes.insert(key, Arc::downgrade(&lane));
    lane
}

#[cfg(any(test, feature = "test-support"))]
pub fn running_for_test(channel: u64) -> bool {
    LANES.lock().unwrap().iter().any(|(&(id, _), l)| {
        id == channel
            && l.upgrade()
                .is_some_and(|l| l.passing.load(Ordering::Relaxed))
    })
}

pub fn wake(drive: Arc<Drive>) {
    crate::services::tui_o::store::wake_writer(drive.channel);
    request(drive, true);
}

pub(crate) fn arm_deadline(drive: Arc<Drive>) {
    request(drive, false);
}

pub(super) fn notify_follower(channel: u64, mailbox: &ChannelMailboxHandle) -> bool {
    let lane = lane(channel, mailbox);
    let mut slot = lane.request();
    let Some(active) = slot
        .as_mut()
        .filter(|r| r.drive.mailbox.same_actor(mailbox))
    else {
        return false;
    };
    if mailbox.is_closed() || mailbox.recovery_done().is_retired() {
        return false;
    }
    active.pass = active.pass.max(Some(Pass::Follower));
    active.changed = true;
    lane.changed.notify_one();
    drop(slot);
    crate::services::tui_o::store::wake_writer(channel);
    true
}

fn request(drive: Arc<Drive>, wake: bool) {
    let lane = lane(drive.channel, &drive.mailbox);
    let mut slot = lane.request();
    if drive.mailbox.is_closed() || drive.mailbox.recovery_done().is_retired() {
        return;
    }
    if let Some(active) = slot.as_mut() {
        if wake && !lane.passing.load(Ordering::Relaxed) {
            active.drive = drive;
        }
        if wake {
            active.pass = Some(Pass::Wake);
        }
        active.arm |= !wake;
        active.changed = true;
        lane.changed.notify_one();
    } else {
        *slot = Some(Request {
            drive,
            pass: wake.then_some(Pass::Wake),
            arm: !wake,
            changed: true,
        });
        tokio::spawn(run(lane.clone()));
    }
}

async fn run(lane: Arc<Lane>) {
    loop {
        let drive = lane.request().as_ref().unwrap().drive.clone();
        run_actor(&lane, drive.clone()).await;
        lane.passing.store(false, Ordering::Relaxed);
        hold_once::record(drive.channel, None);
        let mut slot = lane.request();
        let request = slot.as_ref().unwrap();
        if request.drive.mailbox.same_actor(&drive.mailbox)
            && (!request.changed || drive.mailbox.recovery_done().is_retired())
        {
            *slot = None;
            return;
        }
    }
}

type Source = (u64, u64);
type Held = (Source, Refusal);
type RunningPass = Pin<Box<dyn Future<Output = Option<Held>> + Send>>;

const RECHECK_SECONDS: [u64; 4] = [1, 2, 5, 10];
pub(super) const WARN_AFTER: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Pass {
    Steer,
    Recheck,
    Follower,
    Due,
    Wake,
}

#[derive(Default)]
struct Recheck {
    source: Option<Source>,
    step: usize,
    at: Option<Instant>,
    held_since: Option<Instant>,
    warned: Option<String>,
}

impl Recheck {
    async fn warn_at(
        &mut self,
        drive: &Drive,
        state: Option<&DriveState>,
        refused: Option<&Refusal>,
        passing: bool,
        changes: &mut Option<pg_wakeup::Subscription>,
    ) -> Option<Instant> {
        let state = state.filter(|state| state.source == self.source)?;
        let source = state.source?;
        let channel = drive.channel;
        let retry = (state.retry.as_ref())
            .filter(|_| state.blocked == Some(DriveBlock::RetryWait))
            .map(|cause| Refusal::BeforeKey(cause.into()));
        let refused = retry.as_ref().or(refused);
        let reason: &(dyn std::fmt::Debug + Sync) = match (&state.blocked, refused) {
            (Some(DriveBlock::HeadInjection), _) => {
                if !passing {
                    log_block(channel, source, DriveBlock::HeadInjection);
                }
                return None;
            }
            (Some(DriveBlock::OutstandingClaim), _) | (None, None) if passing => return None,
            _ if hold_once::waits_for_turn(state.blocked, refused) => {
                if self.held_since.take().is_some() {
                    ops_alerts::released_input(channel, false);
                }
                self.warned = None;
                return None;
            }
            (None, None) if self.warned.is_some() => return None,
            (None, None) => {
                self.held_since = None;
                return None;
            }
            (_, Some(reason)) => reason,
            (Some(blocked), None) => blocked,
        };
        let name = format!("{reason:?}");
        if self.warned.as_ref() == Some(&name) {
            return None;
        }
        if self.warned.take().is_some() {
            self.held_since = None;
        }
        #[cfg(not(unix))]
        let _ = changes;
        #[cfg(unix)]
        if let Some(super::delay_notice::DelayNotice::Discord(shared)) = &drive.notice {
            *changes = shared
                .pg_pool
                .as_ref()
                .map(|pool| pg_wakeup::subscribe(pool, pg_wakeup::Topic::SessionChoice));
            match crate::services::chat::session_choice::waiting(shared, channel).await {
                Ok(Some(_)) => {
                    self.held_since = None;
                    return None;
                }
                Err(_) => return Some(Instant::now() + Duration::from_millis(TICK_RETRY_MS)),
                Ok(None) if state.changes.has_changed().unwrap_or(true) => return None,
                Ok(None) => {}
            }
        }
        let started = *self.held_since.get_or_insert_with(Instant::now);
        let elapsed = started.elapsed();
        if elapsed >= WARN_AFTER {
            self.warned = Some(name);
            ops_alerts::held_input(channel, source.0, elapsed.as_secs(), reason);
            tracing::warn!(
                channel_id = channel,
                message_id = source.0,
                queued_generation = source.1,
                ?reason,
                held_ms = elapsed.as_millis() as u64,
                "owner front held for 120 seconds"
            );
        }
        self.warned.is_none().then_some(started + WARN_AFTER)
    }
}

fn log_block(channel: u64, source: Source, reason: DriveBlock) {
    static BLOCKS: LazyLock<Observations<u64, (Source, DriveBlock)>> =
        LazyLock::new(Observations::default);
    if BLOCKS.record(channel, (source, reason)) != Change::Repeated {
        tracing::info!(
            channel_id = channel,
            message_id = source.0,
            queued_generation = source.1,
            ?reason,
            "owner front blocked"
        );
    }
}

struct DeadlineRetry {
    due_ms: u64,
    failures: u32,
    wake: Option<Instant>,
}

impl DeadlineRetry {
    fn failed(due_ms: u64, previous_failures: u32, alarm: impl FnOnce(Alarm)) -> Self {
        let failures = previous_failures + 1;
        let disposition = resolve(
            Failure::Transient(RetryBudget::Attempts {
                used: failures,
                cap: TICK_FAILURE_CAP,
            }),
            alarm,
        );
        Self {
            due_ms,
            failures,
            wake: (disposition == Disposition::RetryWithCap)
                .then(|| Instant::now() + Duration::from_millis(TICK_RETRY_MS)),
        }
    }

    fn next_at(&self, due_ms: u64, delivery_due: Instant) -> Option<Instant> {
        if self.due_ms == due_ms {
            self.wake.map(|retry| delivery_due.max(retry))
        } else {
            Some(delivery_due)
        }
    }
}

async fn run_actor(lane: &Lane, mut drive: Arc<Drive>) {
    let mut recheck = Recheck::default();
    let mut held: Option<Held> = None;
    let mut pass: Option<RunningPass> = None;
    let mut observing: Option<super::held_watch::Look> = None;
    let mut next_pass = None;
    let mut deadline_retry: Option<DeadlineRetry> = None;
    let mut armed_during_pass = false;
    let mut shutdown_changes = drive.shutdown.as_ref().map(|reader| reader.changes());

    loop {
        let request = {
            let mut slot = lane.request();
            let request = slot.as_mut().unwrap();
            (request.drive.mailbox.same_actor(&drive.mailbox)
                && !drive.mailbox.recovery_done().is_retired())
            .then(|| {
                request.changed = false;
                (
                    request.drive.clone(),
                    request.pass.take(),
                    std::mem::take(&mut request.arm),
                )
            })
        };
        let Some((latest, requested, arm)) = request else {
            super::held_watch::discard(&drive, super::held_watch::Verdict::End);
            if let Some(work) = pass {
                work.await;
            }
            return;
        };
        if pass.is_none() && !Arc::ptr_eq(&drive, &latest) {
            drive = latest;
            shutdown_changes = drive.shutdown.as_ref().map(|reader| reader.changes());
        }
        armed_during_pass |= arm;
        if requested == Some(Pass::Wake) {
            recheck.step = 0;
            recheck.at = None;
        }

        let notices = staged(&drive) && drive.notice.is_some();
        let mut state = drive.state(notices).await;
        let source = state.as_ref().and_then(|state| state.source);
        if source.is_none() {
            use super::held_watch::{self, Verdict};
            let expired = if let Some((message, generation)) = recheck.source {
                held_watch::readiness_refused(&drive, message, Some(generation)).await
            } else {
                false
            };
            if expired || !held_watch::keeps_actor(&drive) {
                held_watch::discard(&drive, if expired { Verdict::Wake } else { Verdict::End });
                observing = None;
            }
            if expired {
                next_pass = next_pass.max(Some(Pass::Due));
            }
        }
        if (pass.is_none() || source.is_none()) && recheck.source != source {
            let current_hold = held
                .as_ref()
                .is_some_and(|(front, _)| Some(*front) == source);
            if !current_hold {
                hold_once::record(drive.channel, None);
                held = None;
            }
            recheck = Recheck {
                source,
                ..Recheck::default()
            };
            deadline_retry = None;
        }

        let shutdown = shutting_down(drive.shutdown.as_ref());
        if shutdown {
            recheck.at = None;
            if pass.is_none() && drive.shutdown.as_ref().is_some_and(GrantFence::stopped) {
                rest_front_hold(&drive).await;
            }
        }
        let refused = held
            .as_ref()
            .filter(|(front, _)| Some(*front) == source)
            .map(|(_, reason)| reason);
        let custody_retry = refused == Some(&Refusal::BeforeKey(Cause::CustodyRetry));
        next_pass = [next_pass, requested]
            .into_iter()
            .flatten()
            .filter(|kind| *kind != Pass::Follower || refused.is_none())
            .max();
        if !shutdown
            && pass.is_none()
            && let Some(kind) = next_pass.take()
        {
            recheck.at = None;
            lane.passing.store(true, Ordering::Relaxed);
            pass = Some(Box::pin(run_pass(drive.clone(), kind)));
        }
        if pass.is_none() {
            if super::held_watch::keeps_actor(&drive) {
                recheck.at = None;
            } else if state.is_none() {
                return;
            } else if !shutdown && source.is_some() && !custody_retry {
                recheck.at.get_or_insert_with(|| {
                    Instant::now() + Duration::from_secs(RECHECK_SECONDS[recheck.step])
                });
            }
        }

        let mut choices = None;
        let passing = pass.is_some();
        let warn = recheck
            .warn_at(&drive, state.as_ref(), refused, passing, &mut choices)
            .await;
        let due_ms = state
            .as_ref()
            .filter(|_| !passing || armed_during_pass)
            .filter(|state| state.source.is_none() || !shutdown)
            .and_then(|state| state.due);
        let due = due_ms.and_then(|ms| {
            let at =
                Instant::now() + Duration::from_millis(ms.saturating_sub(wall_ms(drive.channel)));
            deadline_retry
                .as_ref()
                .map_or(Some(at), |retry| retry.next_at(ms, at))
        });
        let look = if !passing && observing.is_none() {
            super::held_watch::next_look(&drive)
        } else {
            None
        };
        let next_timer = [due, recheck.at, warn, look].into_iter().flatten().min();
        tokio::select! {
            biased;
            _ = drive.mailbox.recovery_done().wait_for_retirement() => {}
            result = async {
                match pass.as_mut() {
                    Some(work) => work.await,
                    None => pending().await,
                }
            } => {
                if result.is_some() {
                    super::held_watch::defer_look(&drive);
                }
                held = result;
                pass = None;
                armed_during_pass = false;
                lane.passing.store(false, Ordering::Relaxed);
            }
            ready = async {
                match observing.as_mut() {
                    Some(work) => work.await,
                    None => pending().await,
                }
            } => {
                observing = None;
                if ready {
                    crate::services::tui_o::store::wake_writer(drive.channel);
                    next_pass = Some(Pass::Wake);
                    recheck.at = None;
                    recheck.step = 0;
                }
            }
            _ = async {
                match next_timer {
                    Some(at) => sleep_until(at).await,
                    None => pending().await,
                }
            } => {
                if let Some(ms) = due_ms.filter(|_| due == next_timer) {
                    match settle_due(&drive, notices).await {
                        Ok(regrant) => {
                            deadline_retry = None;
                            if regrant {
                                next_pass = next_pass.max(Some(Pass::Due));
                            }
                        }
                        Err(error) => {
                            let previous_failures = deadline_retry.as_ref()
                                .filter(|retry| retry.due_ms == ms)
                                .map_or(0, |retry| retry.failures);
                            if previous_failures == 0 {
                                tracing::warn!(channel_id = drive.channel, %error, "owner deadline unsettled");
                            }
                            deadline_retry = Some(DeadlineRetry::failed(ms, previous_failures, |alarm| {
                                tracing::error!(
                                    channel_id = drive.channel, due_ms = ms, %error, ?alarm,
                                    "owner deadline settlement retry cap reached; custody retained"
                                );
                            }));
                        }
                    }
                } else if look == next_timer {
                    observing = super::held_watch::look(drive.clone(), || {
                        lane.request().as_ref().is_some_and(|request| {
                            request.drive.mailbox.same_actor(&drive.mailbox)
                                && (shutdown || request.pass != Some(Pass::Wake))
                        })
                    });
                } else if recheck.at == next_timer {
                    recheck.step = (recheck.step + 1).min(RECHECK_SECONDS.len() - 1);
                    next_pass = next_pass.max(Some(Pass::Recheck));
                    recheck.at = None;
                }
            }
            _ = lane.changed.notified() => {}
            Some(()) = async {
                choices.as_mut()?.changed().await;
                Some(())
            } => {}
            _ = async {
                if let Some(changes) = &mut shutdown_changes {
                    let _ = changes.changed().await;
                } else {
                    pending().await
                }
            } => {
                if !shutting_down(drive.shutdown.as_ref()) {
                    next_pass = Some(Pass::Wake);
                    recheck.at = None;
                    recheck.step = 0;
                }
            }
            _ = async {
                if let Some(state) = &mut state {
                    let _ = state.changes.changed().await;
                } else {
                    pending().await
                }
            } => {}
        }
    }
}

pub async fn steer_waiting(drive: Arc<Drive>) -> bool {
    let waiting = || {
        drive.mailbox.v2_request(|slot| {
            let owner = slot.as_ref().ok_or("V2 not adopted")?;
            Ok(owner.snapshot.items.iter().any(steerable))
        })
    };
    match waiting().await {
        Ok(false) => true,
        Ok(true) => {
            run_pass(drive.clone(), Pass::Steer).await;
            waiting().await == Ok(false)
        }
        Err(_) => false,
    }
}

async fn run_pass(drive: Arc<Drive>, pass: Pass) -> Option<Held> {
    let mut stalled = false;
    let mut settle = pass != Pass::Recheck;
    let mut held_front = None;
    let lane = lane(drive.channel, &drive.mailbox);
    while let Some((front, timed, _order)) = next_grant(&lane, &drive, stalled, pass).await {
        let message = front.1.message_id;
        let judged = front.clone();
        if timed {
            arm_deadline(drive.clone());
        }
        let timing = crate::logging::intake_timing::span_for(message);
        crate::logging::intake_timing::mark_message(
            message,
            crate::logging::intake_timing::Stage::Front,
        );
        let handoff = tracing::Instrument::instrument((drive.handoff)(front), timing);
        let (result, effects_episode) = hold_once::judge(handoff).await;
        if result.is_ok() {
            ops_alerts::released_input(drive.channel, true);
        }
        let mut is_held = result.is_err() && held(&drive, message).await;
        if !is_held
            && let Err(error) = &result
            && let Refusal::BeforeKey(cause) = error.proof()
        {
            let retry = cause == Cause::IdleUnobserved;
            if timed || retry {
                let now = wall_ms(drive.channel);
                let front = judged.clone();
                let recorded = drive.mailbox.v2_request(move |slot| {
                    let owner = slot.as_mut().ok_or("V2 not adopted")?;
                    if timed {
                        owner.keep_pre_reserve_episode(&front)?;
                    }
                    Ok(retry && owner.retry_idle_observer(&front, now, timed)?)
                });
                match recorded.await {
                    Ok(retrying) => {
                        is_held = retrying;
                        arm_deadline(drive.clone());
                    }
                    Err(error) => {
                        tracing::warn!(channel_id = drive.channel, %error, "pre-reserve hold not recorded");
                    }
                }
            }
        }
        if !is_held
            && let Err(error) = &result
            && error.proof().no_key()
        {
            let front = judged.clone();
            let kept = drive.mailbox.v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("V2 not adopted")?;
                Ok(!owner.front_outstanding()
                    && owner.hold_front(&front).is_ok()
                    && owner.take_held(message))
            });
            is_held = kept.await.unwrap_or(false);
        }
        tracing::info!(
            channel_id = drive.channel,
            message_id = message,
            delivered = result.is_ok(),
            held = is_held,
            at_ms = chrono::Utc::now().timestamp_millis(),
            "owner front handoff"
        );
        let episode = match &result {
            Err(error) if is_held => {
                held_front = Some(((message, judged.1.queued_generation), error.proof()));
                Some(effects_episode.unwrap_or_else(|| {
                    hold_once::Episode::of(&drive.mailbox, drive.channel, &judged, error)
                }))
            }
            _ => None,
        };
        let repeated = hold_once::record(drive.channel, episode) == Change::Repeated;
        settle |= !repeated;
        if let Err(error) = &result
            && !repeated
        {
            tracing::warn!(channel_id = drive.channel, %error, "owner front not delivered");
        }
        if let Some((source, _)) = &held_front {
            let source = *source;
            let watched = drive.clone();
            let _ =
                drive
                    .mailbox
                    .v2_request(move |slot| {
                        if slot.as_ref().and_then(|owner| owner.front()).is_some_and(
                            |(_, front)| (front.message_id, front.queued_generation) == source,
                        ) {
                            super::held_watch::rewatch(watched, source, repeated);
                        }
                        Ok(())
                    })
                    .await;
            break;
        }
        use crate::logging::intake_timing::{Outcome, finish_message};
        let refused = result.as_ref().err().map(|error| {
            let outcome = match error.proof() {
                Refusal::BeforeKey(_) => Outcome::NotSent,
                Refusal::Unknown => Outcome::Failed,
            };
            (outcome, error.as_str())
        });
        finish_message(message, refused);
        stalled = result.is_err();
    }
    if settle && let Some(settled) = &drive.settled {
        settled().await;
    }
    held_front
}

async fn rest_front_hold(drive: &Drive) {
    let rested = drive.mailbox.v2_request(|slot| {
        let owner = slot.as_mut().ok_or("V2 not adopted")?;
        match owner.front() {
            Some(front) if owner.front_hold().is_some() => owner.end_episode_for_turn(&front),
            _ => Ok(()),
        }
    });
    if let Err(error) = rested.await {
        tracing::warn!(channel_id = drive.channel, %error, "stopped front keeps its readiness clock");
    }
}

async fn settle_due(drive: &Arc<Drive>, notices: bool) -> Result<bool, String> {
    let now = wall_ms(drive.channel);
    let shutdown = drive.shutdown.clone();
    let choice = match &drive.notice {
        #[cfg(unix)]
        Some(super::delay_notice::DelayNotice::Discord(shared)) if staged(drive) => {
            crate::services::chat::session_choice::waiting(shared, drive.channel).await
        }
        _ => Ok::<_, String>(None::<(String, Option<u64>)>),
    };
    let waiting = choice.as_ref().map(Option::is_some).map_err(Clone::clone);
    let (claimed, regrant) = drive
        .mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            if (shutting_down(shutdown.as_ref())
                && owner
                    .drive_state(notices)
                    .is_some_and(|state| state.source.is_some()))
                || owner.drive_due(notices).is_none_or(|due| now < due)
            {
                return Ok((None, false));
            }
            let deadline = owner.deadline_due().is_some_and(|due| now >= due);
            let choosing = owner.front_due().is_some_and(|due| now >= due) && waiting?;
            if !choosing {
                owner.tick(now)?;
            }
            let claimed = if notices {
                owner.claim_hold_notice(now)?
            } else {
                None
            };
            if choosing {
                owner.settle_choice_wait(now, false)?;
                owner.tick(now)?;
            }
            let regrant = deadline || claimed.as_ref().is_none_or(|claim| !claim.delivered);
            Ok((claimed, regrant))
        })
        .await?;
    if let Some(claimed) = claimed {
        super::delay_notice::spawn(drive.clone(), claimed, choice.ok().flatten());
    }
    if regrant {
        crate::services::tui_o::store::wake_writer(drive.channel);
    }
    Ok(regrant)
}

async fn held(drive: &Drive, message: u64) -> bool {
    let held = drive.mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("V2 not adopted")?;
        Ok(owner.take_held(message))
    });
    held.await.unwrap_or(false)
}

pub fn shutting_down(reader: Option<&GrantFence>) -> bool {
    reader.is_some_and(|reader| reader.closed())
}

pub fn during_grant<T>(reader: Option<&GrantFence>, f: impl FnOnce() -> T) -> Option<T> {
    match reader {
        Some(reader) => reader.while_running(f),
        None => Some(f()),
    }
}

pub(crate) async fn prefer_idle_imessage(mailbox: &ChannelMailboxHandle, front: &Front) -> Attempt {
    use super::refusal::{Failure, NoKey};
    if crate::services::imsg_reply::channel_role().is_none() {
        return Ok(());
    }
    let granted = front.clone();
    let moved = mailbox
        .v2_request(move |slot| {
            slot.as_mut()
                .ok_or("V2 not adopted")?
                .prefer_imessage(&granted)
        })
        .await?;
    if moved {
        return Err(Failure::veto(NoKey::new(
            Cause::FrontChanged,
            "imessage first",
        )));
    }
    Ok(())
}

#[cfg(any(test, feature = "test-support"))]
async fn grant(drive: &Drive, stalled: bool, pass: Pass) -> Option<(Front, bool)> {
    next_grant(&lane(drive.channel, &drive.mailbox), drive, stalled, pass)
        .await
        .map(|(front, timed, _)| (front, timed))
}

fn routine(item: &PendingQueueItem) -> bool {
    item.queued_execution().is_some_and(|ctx| {
        crate::domain::agent_handoff::is_routine_input(ctx["source"].as_str(), ctx.get("metadata"))
    })
}

async fn next_grant<'a>(
    lane: &'a Lane,
    drive: &Drive,
    stalled: bool,
    pass: Pass,
) -> Option<(Front, bool, Option<tokio::sync::MutexGuard<'a, ()>>)> {
    use crate::services::agy_acp::recorded_steering::active_for;
    use crate::services::session_host::surface_policy::uses_relay;

    if shutting_down(drive.shutdown.as_ref()) {
        return None;
    }
    let episode = staged(drive).then(|| wall_ms(drive.channel));
    let recheck = matches!(pass, Pass::Recheck | Pass::Steer);
    let shutdown = drive.shutdown.clone();
    let channel = drive.channel;
    let mut order = None;
    let steering = if let Some(super::delay_notice::DelayNotice::Discord(shared)) = &drive.notice
        && uses_relay(&shared.provider, channel)
        && shared.pg_pool.is_some()
        && let Some(seat) = active_for(channel, shared.provider.as_str())
    {
        order = Some(lane.steering.lock().await);
        shared
            .joins_turn(channel)
            .await
            .then(|| (shared.provider.clone(), seat))
    } else {
        None
    };
    let running = drive.mailbox.has_active_turn().await.unwrap_or(true);
    let granted = drive
        .mailbox
        .v2_request(move |slot| {
            if shutting_down(shutdown.as_ref()) {
                return Ok(Err(None));
            }
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            let steering = steering.is_some_and(|(provider, seat)| {
                owner.is_for(&provider)
                    && active_for(channel, provider.as_str())
                        .is_some_and(|active| Arc::ptr_eq(&seat, &active))
            });
            if (stalled || recheck || steering) && owner.front_outstanding() {
                return Ok(Err(owner.front_state()));
            }
            let eligible = if steering {
                owner.snapshot.items.iter().position(steerable)
            } else {
                None
            };
            if let Some(index @ 1..) = eligible
                && !owner.promote(index)?
            {
                return Ok(Err(owner.front_state()));
            }
            if pass == Pass::Steer && eligible.is_none() {
                return Ok(Err(None));
            }
            let mut front = owner.front();
            let acp = owner
                .provider()
                .is_some_and(|provider| uses_relay(&provider, channel));
            if eligible.is_none()
                && let Some(waiting) = front.as_ref()
                && (running || routine(&waiting.1))
            {
                let source = (waiting.1.message_id, waiting.1.queued_generation);
                let waits = running && (acp || owner.waits_for_turn(0));
                let starting = (acp || !waits) && owner.front_outstanding();
                let moved = !starting
                    && owner.prefer_person(waiting, |text| !running || acp || joins_text(text))?;
                if waits && (acp || !moved) {
                    return Ok(Err(Some(FrontState {
                        source,
                        blocked: Some(DriveBlock::TurnRunning),
                    })));
                }
                front = owner.front();
            }
            during_grant(shutdown.as_ref(), || {
                let Some(front) = front else {
                    return Ok(Err(owner.front_state()));
                };
                if (recheck && owner.retry_waiting_for_recheck(&front))
                    || !owner.grant_front(&front)?
                {
                    return Ok(Err(Some(FrontState {
                        source: (front.1.message_id, front.1.queued_generation),
                        blocked: Some(DriveBlock::RetryWait),
                    })));
                }
                if let Some(now) = episode {
                    owner.open_episode(&front, now);
                }
                let number = owner.grant_number_of(&front);
                Ok(Ok((front, number, eligible.is_some())))
            })
            .unwrap_or(Ok(Err(None)))
        })
        .await;
    let (front, number, joining) = match granted {
        Ok(Ok(granted)) => granted,
        Ok(Err(refused)) => {
            if let Some(FrontState {
                source,
                blocked: Some(reason),
            }) = refused
            {
                log_block(drive.channel, source, reason);
            }
            return None;
        }
        Err(error) => {
            tracing::warn!(channel_id = drive.channel, %error, "owner front unavailable");
            return None;
        }
    };
    if withdraw_on_shutdown(&drive.mailbox, drive.shutdown.as_ref(), &front, number).await {
        return None;
    }
    Some((front, episode.is_some(), order.filter(|_| joining)))
}

pub async fn withdraw_on_shutdown(
    mailbox: &ChannelMailboxHandle,
    shutdown: Option<&GrantFence>,
    front: &Front,
    number: Option<u64>,
) -> bool {
    if !shutting_down(shutdown) {
        return false;
    }
    if let Some(number) = number {
        let front = front.clone();
        let _ = mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("V2 not adopted")?;
                if owner.grant_number_of(&front) == Some(number) {
                    owner.hold_front(&front)?;
                }
                Ok(())
            })
            .await;
    }
    true
}

#[cfg(all(test, unix))]
#[path = "drive_tests.rs"]
mod tests;

#[cfg(any(test, feature = "test-support"))]
pub async fn grant_stalled_for_tests(mailbox: ChannelMailboxHandle, channel: u64) -> Option<Front> {
    grant(
        &Drive {
            shutdown: None,
            mailbox,
            channel,
            handoff: Arc::new(|_| Box::pin(async { Ok(()) })),
            settled: None,
            notice: None,
        },
        true,
        Pass::Wake,
    )
    .await
    .map(|(front, _)| front)
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_clock {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};

    static CLOCKS: LazyLock<Mutex<HashMap<u64, (u64, tokio::time::Instant)>>> =
        LazyLock::new(Mutex::default);

    pub fn pin(channel: u64, start_ms: u64) {
        CLOCKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(channel, (start_ms, tokio::time::Instant::now()));
    }

    pub(super) fn now(channel: u64) -> Option<u64> {
        let clocks = CLOCKS.lock().unwrap_or_else(|e| e.into_inner());
        let (start, at) = clocks.get(&channel)?;
        Some(start + at.elapsed().as_millis() as u64)
    }
}
