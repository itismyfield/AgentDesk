//! The owner's execution entry: one drive per channel grants the owner's unattempted front, hands
//! it to a turn and, once that local transaction settled, takes the next front.
#![cfg(unix)]
use std::collections::HashMap;
use std::future::{Future, pending};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep_until};

use super::hold_once;
use super::refusal::{Attempt, Cause, Refusal};
use crate::logging::observation::Change;
use crate::services::turn_orchestrator::queued_head::v2::DriveBlock;
use crate::services::turn_orchestrator::{ChannelMailboxHandle, PendingQueueItem};
use adk_failure_policy::{Alarm, Disposition, Failure, RetryBudget, resolve};

/// The owner's granted front: its slot's ticket and the original.
pub type Front = (Option<String>, PendingQueueItem);
/// The right to reserve one front with the originals merged behind it when it was claimed, spent
/// from its grant by the owner's turn claim; it moves, never copies, from that claim to the reserve.
pub struct FrontClaim(Front, Vec<PendingQueueItem>, u64);

impl FrontClaim {
    pub fn front(&self) -> &Front {
        &self.0
    }

    /// The queued originals behind the front that its one prompt carries, in arrival order.
    pub fn followers(&self) -> &[PendingQueueItem] {
        &self.1
    }

    /// The owner's number for this claim; only the current claim of that owner reserves.
    pub fn number(&self) -> u64 {
        self.2
    }
}

/// The owner's turn claim on a front the drive granted; `None` when the owner refuses it.
pub async fn claim_turn(
    mailbox: &ChannelMailboxHandle,
    message: u64,
    front: &Front,
) -> Result<Option<FrontClaim>, String> {
    let front = front.clone();
    let claimed = mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("V2 not adopted")?;
        let claimed = owner.claim_turn(message, &front);
        Ok(claimed.map(|front| FrontClaim(front, owner.followers(), owner.claim_number())))
    });
    claimed.await
}

/// Runs one granted front to its local settlement; the AI's completion is not awaited.
pub type Handoff =
    Arc<dyn Fn(Front) -> Pin<Box<dyn Future<Output = Attempt> + Send>> + Send + Sync>;

/// Runs once a pass found no front left to hand; the notices the owner owes post here.
pub type Settled = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

pub struct Drive {
    pub mailbox: ChannelMailboxHandle,
    pub channel: u64,
    pub handoff: Handoff,
    pub settled: Option<Settled>,
    /// Sends a held front's delay notices; without it the drive claims none.
    pub notice: Option<super::delay_notice::DelayNotice>,
}

/// A failed tick is tried again this long after it, never at once for a due already past.
const TICK_RETRY_MS: u64 = 5_000;
const TICK_FAILURE_CAP: u32 = 12;

/// Whether the staged pre-key hold policy governs this drive's channel.
fn staged(drive: &Drive) -> bool {
    crate::services::claude_tui::owner_input::pre_key_hold_enabled(drive.channel)
}

/// The owner's wall clock in milliseconds; a test pins it to its paused Tokio clock.
pub(super) fn wall_ms(channel: u64) -> u64 {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(now) = test_clock::now(channel) {
        return now;
    }
    let _ = channel;
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

type HoldBoundCheck = fn(Arc<Drive>) -> Pin<Box<dyn Future<Output = ()> + Send>>;

/// The runtime's hold check, connected by the intake owner.
pub struct HoldBoundHooks {
    pub sync_front: fn(u64, &ChannelMailboxHandle, Option<&Front>),
    pub due: fn(&Drive) -> Option<Instant>,
    pub check: HoldBoundCheck,
}

static HOLD_BOUND: OnceLock<HoldBoundHooks> = OnceLock::new();

pub fn install_hold_bound(hooks: HoldBoundHooks) {
    HOLD_BOUND.get_or_init(|| hooks);
}

#[derive(Default)]
struct Lane {
    request: Mutex<Option<Request>>,
    changed: Notify,
    passing: AtomicBool,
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

fn lane(channel: u64) -> Arc<Lane> {
    static LANES: OnceLock<Mutex<HashMap<u64, Weak<Lane>>>> = OnceLock::new();
    let mut lanes = LANES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    lanes.retain(|_, lane| lane.strong_count() > 0);
    if let Some(lane) = lanes.get(&channel).and_then(Weak::upgrade) {
        return lane;
    }
    let lane = Arc::new(Lane::default());
    lanes.insert(channel, Arc::downgrade(&lane));
    lane
}

#[cfg(any(test, feature = "test-support"))]
pub fn running_for_test(channel: u64) -> bool {
    lane(channel).passing.load(Ordering::Relaxed)
}

/// Wakes the channel's drive and restarts its recheck backoff.
pub fn wake(drive: Arc<Drive>) {
    crate::services::tui_o::store::wake_writer(drive.channel);
    request(drive, Some(Pass::Wake));
}

/// Refreshes the exact deadline, including while a handoff is pending.
pub(crate) fn arm_deadline(drive: Arc<Drive>) {
    request(drive, None);
}

pub(super) fn enqueue_active(channel: u64, mailbox: &ChannelMailboxHandle) -> bool {
    let lane = lane(channel);
    let mut slot = lane.request();
    let Some(active) = slot
        .as_mut()
        .filter(|r| r.drive.mailbox.same_actor(mailbox))
    else {
        return false;
    };
    active.pass = active.pass.max(Some(Pass::Enqueue));
    active.changed = true;
    lane.changed.notify_one();
    drop(slot);
    crate::services::tui_o::store::wake_writer(channel);
    true
}

fn request(drive: Arc<Drive>, pass: Option<Pass>) {
    let lane = lane(drive.channel);
    let mut slot = lane.request();
    if drive.mailbox.is_closed() || drive.mailbox.recovery_done().is_retired() {
        return;
    }
    if let Some(active) = slot.as_mut() {
        let replaced = !active.drive.mailbox.same_actor(&drive.mailbox);
        if replaced && pass.is_none() {
            return;
        }
        if replaced || (pass.is_some() && !lane.passing.load(Ordering::Relaxed)) {
            active.drive = drive;
        }
        active.arm = pass.is_none() || (!replaced && active.arm);
        active.pass = active.pass.max(pass);
        active.changed = true;
        lane.changed.notify_one();
    } else {
        *slot = Some(Request {
            drive,
            pass,
            arm: pass.is_none(),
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
type Held = (Source, hold_once::Reason);
type RunningPass = Pin<Box<dyn Future<Output = Option<Held>> + Send>>;

const RECHECK_SECONDS: [u64; 4] = [1, 2, 5, 10];
const WARN_AFTER: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Pass {
    Recheck,
    Enqueue,
    Due,
    Wake,
}

#[derive(Default)]
struct Recheck {
    source: Option<Source>,
    step: usize,
    at: Option<Instant>,
    held_since: Option<Instant>,
    warned: bool,
}

impl Recheck {
    fn warn_at(
        &mut self,
        channel: u64,
        source: Source,
        reason: &dyn std::fmt::Debug,
    ) -> Option<Instant> {
        let started = *self.held_since.get_or_insert_with(Instant::now);
        if !self.warned && started.elapsed() >= WARN_AFTER {
            self.warned = true;
            tracing::warn!(
                channel_id = channel,
                message_id = source.0,
                queued_generation = source.1,
                ?reason,
                held_ms = started.elapsed().as_millis() as u64,
                "owner front held for 120 seconds"
            );
        }
        (!self.warned).then_some(started + WARN_AFTER)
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
    let mut next_pass = None;
    let mut deadline_retry: Option<DeadlineRetry> = None;
    let mut armed_during_pass = false;
    let mut bound_check = None;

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
            if let Some(check) = bound_check {
                check.await;
            }
            return;
        };
        if pass.is_none() {
            drive = latest;
        }
        armed_during_pass |= arm;
        if requested.is_some() {
            recheck.step = 0;
            recheck.at = None;
            next_pass = next_pass.max(requested);
        }

        let notices = staged(&drive) && drive.notice.is_some();
        let mut state = super::recovery::drive_state(&drive.mailbox, notices).await;
        let source = state.as_ref().map(|state| state.source);
        let hooks = HOLD_BOUND.get();
        if source.is_none() {
            if let Some(hooks) = hooks {
                (hooks.sync_front)(drive.channel, &drive.mailbox, None);
            }
            use super::held_watch::{self, Verdict};
            let expired = if let Some((message, generation)) = recheck.source {
                held_watch::readiness_refused(&drive, message, Some(generation)).await
            } else {
                false
            };
            held_watch::discard(&drive, if expired { Verdict::Wake } else { Verdict::End });
            if expired {
                next_pass = next_pass.max(Some(Pass::Due));
            }
        }
        if (pass.is_none() || source.is_none()) && recheck.source != source {
            let current_hold = held
                .as_ref()
                .is_some_and(|(front, _)| Some(*front) == source);
            if !current_hold {
                // The old watch may still owe one wake for the moved front.
                hold_once::record(drive.channel, None);
                held = None;
            }
            recheck = Recheck {
                source,
                ..Recheck::default()
            };
            deadline_retry = None;
        }

        let custody_retry = held.as_ref().is_some_and(|(front, reason)| {
            Some(*front) == source && reason.waits_for_custody_retry()
        });
        if pass.is_none()
            && let Some(kind) = next_pass.take()
        {
            recheck.at = None;
            let covered = state
                .as_ref()
                .is_some_and(|state| super::held_watch::covers(&drive, state.source));
            let blocked = match kind {
                Pass::Recheck => covered || custody_retry,
                Pass::Enqueue => covered,
                Pass::Due | Pass::Wake => false,
            };
            if !blocked {
                lane.passing.store(true, Ordering::Relaxed);
                pass = Some(Box::pin(run_pass(drive.clone(), kind)));
            }
        }
        if pass.is_none() {
            if source.is_none() {
                if bound_check.is_none() {
                    return;
                }
            } else if !custody_retry {
                recheck.at.get_or_insert_with(|| {
                    Instant::now() + Duration::from_secs(RECHECK_SECONDS[recheck.step])
                });
            }
        }

        let warn = state.as_ref().and_then(|state| {
            if Some(state.source) != recheck.source {
                return None;
            }
            let reason: &dyn std::fmt::Debug = match (state.blocked, &held) {
                (Some(DriveBlock::HeadInjection), _) => return None,
                (Some(DriveBlock::OutstandingClaim), _) if pass.is_some() => return None,
                (_, Some((front, reason))) if *front == state.source => reason,
                (Some(ref blocked), _) => {
                    return recheck.warn_at(drive.channel, state.source, blocked);
                }
                _ => return None,
            };
            recheck.warn_at(drive.channel, state.source, reason)
        });
        // An in-flight handoff owns its new head until it asks the drive to time it.
        let due_ms = state
            .as_ref()
            .filter(|_| pass.is_none() || armed_during_pass)
            .and_then(|state| state.due);
        let due = due_ms.and_then(|ms| {
            let at =
                Instant::now() + Duration::from_millis(ms.saturating_sub(wall_ms(drive.channel)));
            deadline_retry
                .as_ref()
                .map_or(Some(at), |retry| retry.next_at(ms, at))
        });
        let bound_due = hooks
            .filter(|_| source.is_some() && bound_check.is_none())
            .and_then(|hooks| (hooks.due)(&drive));
        let next_timer = [due, recheck.at, warn, bound_due]
            .into_iter()
            .flatten()
            .min();
        tokio::select! {
            biased;
            _ = drive.mailbox.recovery_done().wait_for_retirement() => {}
            result = async {
                match pass.as_mut() {
                    Some(work) => work.await,
                    None => pending().await,
                }
            } => {
                held = result;
                pass = None;
                armed_during_pass = false;
                lane.passing.store(false, Ordering::Relaxed);
            }
            _ = async {
                match bound_check.as_mut() {
                    Some(check) => check.await,
                    None => pending().await,
                }
            } => {
                bound_check = None;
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
                } else if let Some(hooks) = hooks.filter(|_| bound_due == next_timer) {
                    bound_check = Some((hooks.check)(drive.clone()));
                } else if recheck.at == next_timer {
                    recheck.step = (recheck.step + 1).min(RECHECK_SECONDS.len() - 1);
                    next_pass = next_pass.max(Some(Pass::Recheck));
                    recheck.at = None;
                }
            }
            _ = lane.changed.notified() => {}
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

async fn run_pass(drive: Arc<Drive>, pass: Pass) -> Option<Held> {
    let mut stalled = false;
    let mut rerouted = false;
    let mut settle = pass != Pass::Recheck;
    let mut held_front = None;
    while let Some((front, timed)) = grant(&drive, stalled, pass).await {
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
        let mut is_held = result.is_err() && held(&drive, message).await;
        if !is_held
            && let Err(error) = &result
            && let Refusal::BeforeKey(cause) = error.proof()
        {
            if cause == Cause::TurnReroute {
                if rerouted {
                    break;
                }
                rerouted = true;
                stalled = false;
                continue;
            }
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
        let episode = match &result {
            Err(error) if is_held => {
                held_front = Some((
                    (message, judged.1.queued_generation),
                    hold_once::Reason::of(error),
                ));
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
            // Register the probe in the same actor turn that checks the held front.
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
        crate::logging::intake_timing::finish_message(
            message,
            &result.clone().map_err(String::from),
        );
        stalled = result.is_err();
    }
    if settle && let Some(settled) = &drive.settled {
        settled().await;
    }
    held_front
}

async fn settle_due(drive: &Arc<Drive>, notices: bool) -> Result<bool, String> {
    let now = wall_ms(drive.channel);
    let (claimed, regrant) = drive
        .mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            if owner.drive_due(notices).is_none_or(|due| now < due) {
                return Ok((None, false));
            }
            let deadline = owner.deadline_due().is_some_and(|due| now >= due);
            owner.tick(now)?;
            let claimed = if notices {
                owner.claim_hold_notice(now)?
            } else {
                None
            };
            let regrant = deadline || claimed.as_ref().is_none_or(|claim| claim.modal.is_none());
            Ok((claimed, regrant))
        })
        .await?;
    if let Some(claimed) = claimed {
        super::delay_notice::spawn(drive.clone(), claimed);
    }
    if regrant {
        crate::services::tui_o::store::wake_writer(drive.channel);
    }
    Ok(regrant)
}

/// Whether the owner held `message` at the front after its handoff refused before any key.
async fn held(drive: &Drive, message: u64) -> bool {
    let held = drive.mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("V2 not adopted")?;
        Ok(owner.take_held(message))
    });
    held.await.unwrap_or(false)
}

/// The owner's unattempted front, granted in the same actor turn that read it. After a failed
/// handoff whose right the queue neither spent nor revoked the front has not moved: none is.
async fn grant(drive: &Drive, stalled: bool, pass: Pass) -> Option<(Front, bool)> {
    // The staged pre-key hold policy times a front's wait from its grant; off, no clock is read.
    let episode = staged(drive).then(|| wall_ms(drive.channel));
    let recheck = pass == Pass::Recheck;
    let (channel, mailbox) = (drive.channel, drive.mailbox.clone());
    let granted = drive
        .mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            let front = owner.front();
            if let Some(hooks) = HOLD_BOUND.get() {
                (hooks.sync_front)(channel, &mailbox, front.as_ref());
            }
            if (stalled || recheck) && owner.front_outstanding() {
                return Ok(None);
            }
            // A front in an armed retry wait waits for its due or a read of its cause.
            if let Some(front) = &front
                && ((recheck && owner.retry_waiting_for_recheck(front))
                    || !owner.grant_front(front)?)
            {
                return Ok(None);
            }
            let Some(front) = front else {
                return Ok(None);
            };
            if let Some(now) = episode {
                owner.open_episode(&front, now);
            }
            Ok(Some((front, episode.is_some())))
        })
        .await;
    granted.unwrap_or_else(|error| {
        tracing::warn!(channel_id = drive.channel, %error, "owner front unavailable");
        None
    })
}

#[cfg(test)]
#[path = "drive_tests.rs"]
mod tests;

#[cfg(any(test, feature = "test-support"))]
pub async fn grant_stalled_for_tests(mailbox: ChannelMailboxHandle, channel: u64) -> Option<Front> {
    grant(
        &Drive {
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

/// Channel-scoped clocks for owner deadlines in tests.
#[cfg(any(test, feature = "test-support"))]
pub mod test_clock {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};
    use tokio::sync::{mpsc, watch};

    enum Clock {
        Tokio(u64, tokio::time::Instant),
        Handoff {
            time: watch::Receiver<u64>,
            armed: mpsc::UnboundedSender<u64>,
        },
    }

    static CLOCKS: LazyLock<Mutex<HashMap<u64, Clock>>> = LazyLock::new(Mutex::default);

    /// Pins this channel's owner wall clock to the paused Tokio clock.
    pub fn pin(channel: u64, start_ms: u64) {
        CLOCKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(channel, Clock::Tokio(start_ms, tokio::time::Instant::now()));
    }

    pub(super) fn now(channel: u64) -> Option<u64> {
        let clocks = CLOCKS.lock().unwrap_or_else(|e| e.into_inner());
        let Clock::Tokio(start, at) = clocks.get(&channel)? else {
            return None;
        };
        Some(start + at.elapsed().as_millis() as u64)
    }

    pub(in crate::services::discord::queue_io::input_owner) fn handoff_now(
        channel: u64,
    ) -> Option<u64> {
        let clocks = CLOCKS.lock().unwrap_or_else(|e| e.into_inner());
        let Clock::Handoff { time, .. } = clocks.get(&channel)? else {
            return None;
        };
        Some(*time.borrow())
    }

    pub struct HandoffClock {
        channel: u64,
        time: watch::Sender<u64>,
        pub armed: mpsc::UnboundedReceiver<u64>,
    }

    impl HandoffClock {
        pub fn advance_to(&self, now: u64) {
            self.time.send_replace(now);
        }
    }

    impl Drop for HandoffClock {
        fn drop(&mut self) {
            CLOCKS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.channel);
        }
    }

    /// Advances handoff retries independently of the runtime clock used for PostgreSQL I/O.
    pub fn handoff(channel: u64, start_ms: u64) -> HandoffClock {
        let (time, clock) = watch::channel(start_ms);
        let (armed, registration) = mpsc::unbounded_channel();
        CLOCKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(channel, Clock::Handoff { time: clock, armed });
        HandoffClock {
            channel,
            time,
            armed: registration,
        }
    }

    pub(in crate::services::discord::queue_io::input_owner) fn handoff_wait(
        channel: u64,
        deadline: u64,
    ) -> Option<impl Future<Output = bool>> {
        let clocks = CLOCKS.lock().unwrap_or_else(|e| e.into_inner());
        let Clock::Handoff { time, armed } = clocks.get(&channel)? else {
            return None;
        };
        let (mut time, armed) = (time.clone(), armed.clone());
        Some(async move {
            let _ = armed.send(deadline);
            time.wait_for(|now| *now >= deadline).await.is_ok()
        })
    }
}
