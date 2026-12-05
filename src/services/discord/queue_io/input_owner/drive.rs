//! The owner's execution entry: one drive per channel grants the owner's unattempted front, hands
//! it to a turn and, once that local transaction settled, takes the next front.
#![cfg(unix)]
use std::collections::HashMap;
use std::future::{Future, pending};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep_until};

use super::hold_once;
use crate::logging::observation::Change;
use crate::services::turn_orchestrator::{ChannelMailboxHandle, PendingQueueItem};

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
    Arc<dyn Fn(Front) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync>;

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

#[derive(Default)]
struct Lane {
    inbox: Mutex<Option<Inbox>>,
    changed: Notify,
}

struct Inbox {
    drive: Arc<Drive>,
    wake: bool,
    arm: bool,
    changed: bool,
}

impl Lane {
    fn inbox(&self) -> std::sync::MutexGuard<'_, Option<Inbox>> {
        self.inbox.lock().unwrap_or_else(|e| e.into_inner())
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

/// Starts the drive or asks the running drive to look again and reset its backoff.
pub fn wake(drive: Arc<Drive>) {
    crate::services::tui_o::store::wake_writer(drive.channel);
    request(drive, true);
}

/// Refreshes the exact deadline, including while the drive awaits a handoff.
pub(crate) fn arm_deadline(drive: Arc<Drive>) {
    request(drive, false);
}

fn request(drive: Arc<Drive>, wake: bool) {
    let lane = lane(drive.channel);
    let mut inbox = lane.inbox();
    if drive.mailbox.is_closed() || drive.mailbox.recovery_done().is_retired() {
        return;
    }
    if let Some(active) = inbox.as_mut() {
        if !active.drive.mailbox.same_actor(&drive.mailbox) {
            if !wake {
                return;
            }
            active.drive = drive;
            active.arm = false;
        }
        active.wake |= wake;
        active.arm |= !wake;
        active.changed = true;
        lane.changed.notify_one();
    } else {
        *inbox = Some(Inbox {
            drive,
            wake,
            arm: !wake,
            changed: true,
        });
        tokio::spawn(run(lane.clone()));
    }
}

async fn run(lane: Arc<Lane>) {
    loop {
        let drive = lane.inbox().as_ref().unwrap().drive.clone();
        run_actor(&lane, &drive).await;
        super::held_watch::discard_except(&drive, None);
        hold_once::record(drive.channel, None);
        let mut inbox = lane.inbox();
        let next = inbox.as_ref().unwrap();
        if next.drive.mailbox.same_actor(&drive.mailbox)
            && (!next.changed || drive.mailbox.recovery_done().is_retired())
        {
            *inbox = None;
            return;
        }
    }
}

type Source = (u64, u64);
type Held = (Source, hold_once::Reason);

const RECHECK_SECONDS: [u64; 4] = [1, 2, 5, 10];
const WARN_AFTER: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Pass {
    Recheck,
    Due,
    Wake,
}

#[derive(Default)]
struct Recheck {
    source: Option<Source>,
    step: usize,
    at: Option<Instant>,
    held: Option<(Instant, bool)>,
}

impl Recheck {
    fn observe(&mut self, drive: &Drive, source: Source, reason: &dyn std::fmt::Debug) {
        let now = Instant::now();
        let (started, warned) = self.held.get_or_insert((now, false));
        if !*warned && started.elapsed() >= WARN_AFTER {
            *warned = true;
            tracing::warn!(
                channel_id = drive.channel,
                message_id = source.0,
                queued_generation = source.1,
                ?reason,
                held_ms = started.elapsed().as_millis() as u64,
                "owner front held for 120 seconds"
            );
        }
    }
}

async fn run_actor(lane: &Lane, drive: &Arc<Drive>) {
    let notices = staged(drive) && drive.notice.is_some();
    let mut recheck = Recheck::default();
    let mut held: Option<Held> = None;
    let mut pass = None;
    let mut deadline_retry: Option<(u64, Instant)> = None;
    let mut next_pass = None;
    let mut watch_due = false;
    loop {
        let requested = {
            let mut inbox = lane.inbox();
            let next = inbox.as_mut().unwrap();
            if next.drive.mailbox.same_actor(&drive.mailbox)
                && !drive.mailbox.recovery_done().is_retired()
            {
                next.changed = false;
                Some((
                    std::mem::take(&mut next.wake),
                    std::mem::take(&mut next.arm),
                ))
            } else {
                None
            }
        };
        let Some((wake, arm)) = requested else {
            super::held_watch::discard_except(drive, None);
            if let Some(work) = pass {
                work.await;
            }
            return;
        };
        if wake {
            recheck.step = 0;
            recheck.at = None;
            next_pass = Some(Pass::Wake);
        }
        watch_due |= arm;
        if pass.is_none()
            && let Some(next) = next_pass.take()
        {
            pass = Some(Box::pin(run_pass(drive, next)));
            recheck.at = None;
        }
        let mut state = super::recovery::drive_state(&drive.mailbox, notices).await;
        let source = state.as_ref().map(|state| state.source);
        if recheck.source != source {
            if recheck.source.is_some()
                && held
                    .as_ref()
                    .is_none_or(|(front, _)| Some(*front) != source)
            {
                hold_once::record(drive.channel, None);
            }
            let same_message = source
                .zip(recheck.source)
                .is_some_and(|(new, old)| new.0 == old.0);
            recheck.source = source;
            recheck.step = 0;
            recheck.at = None;
            recheck.held = None;
            deadline_retry = None;
            let keep = source.filter(|_| !same_message).map(|(message, _)| message);
            super::held_watch::discard_except(drive, keep);
        }
        let mut warn = None;
        if let Some(state) = &state {
            let reason: Option<&dyn std::fmt::Debug> = match (&state.blocked, &held) {
                (Some("head_injection" | "outstanding_claim"), _) => None,
                (_, Some((source, reason))) if *source == state.source => Some(reason),
                (Some(_), _) => Some(&state.blocked),
                _ => None,
            };
            if let Some(reason) = reason {
                recheck.observe(drive, state.source, reason);
                warn = recheck
                    .held
                    .filter(|(_, warned)| !warned)
                    .map(|(start, _)| start + WARN_AFTER);
            }
            if pass.is_none() {
                watch_due = state.due.is_some();
                recheck.at.get_or_insert_with(|| {
                    Instant::now() + Duration::from_secs(RECHECK_SECONDS[recheck.step])
                });
            }
        } else if pass.is_none() {
            return;
        }
        let due_ms = state
            .as_ref()
            .filter(|_| watch_due)
            .and_then(|state| state.due);
        let due = due_ms.map(|due| {
            let at =
                Instant::now() + Duration::from_millis(due.saturating_sub(wall_ms(drive.channel)));
            deadline_retry
                .filter(|(previous, _)| *previous == due)
                .map_or(at, |(_, retry)| at.max(retry))
        });
        // The idle recheck and the owner's wall-clock due share one monotonic sleep.
        let at = [due, recheck.at, warn].into_iter().flatten().min();
        tokio::select! {
            biased;
            _ = drive.mailbox.recovery_done().wait_for_retirement() => {}
            _ = lane.changed.notified() => {}
            result = async {
                match pass.as_mut() {
                    Some(work) => work.await,
                    None => pending().await,
                }
            } => {
                held = result;
                pass = None;
            }
            _ = async {
                match &mut state {
                    Some(state) => { let _ = state.changes.changed().await; }
                    None => pending().await,
                }
            } => {}
            _ = async {
                match at {
                    Some(at) => sleep_until(at).await,
                    None => pending().await,
                }
            } => {
                if let Some(ms) = due_ms.filter(|_| due == at) {
                    let retried = deadline_retry.is_some_and(|(previous, _)| previous == ms);
                    deadline_retry = settle_due(drive, notices, retried).await.map(|at| (ms, at));
                    if deadline_retry.is_none() {
                        next_pass = next_pass.max(Some(Pass::Due));
                    }
                } else if recheck.at == at {
                    recheck.step = (recheck.step + 1).min(RECHECK_SECONDS.len() - 1);
                    next_pass = next_pass.max(Some(Pass::Recheck));
                    recheck.at = None;
                }
            }
        }
    }
}

async fn run_pass(drive: &Arc<Drive>, pass: Pass) -> Option<Held> {
    let mut held_front = None;
    let mut stalled = pass == Pass::Recheck;
    let mut settle = pass != Pass::Recheck;
    while let Some((front, timed)) = grant(drive, stalled).await {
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
        let (result, effects_episode) = hold_once::capture_effects(handoff).await;
        let mut is_held = result.is_err() && held(drive, message).await;
        if !is_held
            && let Err(error) = &result
            && error.starts_with("NotSent(")
        {
            let retry = error == crate::domain::retry_wait::IDLE_UNOBSERVED;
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
                        tracing::warn!(channel_id = drive.channel, %error, "pre-reserve hold not recorded")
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
        // An unchanged autonomous look owes none of the pass's hold effects.
        settle |= !repeated;
        if let Err(error) = &result
            && !repeated
        {
            tracing::warn!(channel_id = drive.channel, %error, "owner front not delivered");
        }
        if held_front.is_some() {
            let _ = super::held_watch::rewatch(drive.clone(), message, repeated, false);
            break;
        }
        crate::logging::intake_timing::finish_message(message, &result);
        stalled = result.is_err();
    }
    if settle && let Some(settled) = &drive.settled {
        settled().await;
    }
    held_front
}

async fn settle_due(drive: &Arc<Drive>, notices: bool, retried: bool) -> Option<Instant> {
    let now = wall_ms(drive.channel);
    let ticked = drive
        .mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            if owner.drive_due(notices).is_none_or(|due| now < due) {
                return Ok(None);
            }
            owner.tick(now)?;
            if notices {
                owner.claim_hold_notice(now)
            } else {
                Ok(None)
            }
        })
        .await;
    match ticked {
        Ok(claimed) => {
            if let Some(claimed) = claimed {
                super::delay_notice::spawn(drive.clone(), claimed);
            }
            crate::services::tui_o::store::wake_writer(drive.channel);
            None
        }
        Err(error) => {
            if !retried {
                tracing::warn!(channel_id = drive.channel, %error, "owner deadline unsettled");
            }
            Some(Instant::now() + Duration::from_millis(TICK_RETRY_MS))
        }
    }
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
async fn grant(drive: &Drive, stalled: bool) -> Option<(Front, bool)> {
    // The staged pre-key hold policy times a front's wait from its grant; off, no clock is read.
    let episode = staged(drive).then(|| wall_ms(drive.channel));
    let granted = drive
        .mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            if stalled && owner.front_outstanding() {
                return Ok(None);
            }
            let front = owner.front();
            // A front in an armed retry wait waits for its due or a read of its cause.
            if let Some(front) = &front
                && ((stalled && owner.retry_waiting_for_recheck(front))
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
    )
    .await
    .map(|(front, _)| front)
}

/// Pins a test channel's owner wall clock to the paused Tokio clock, from `start_ms`.
#[cfg(any(test, feature = "test-support"))]
pub mod test_clock {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};

    static CLOCKS: LazyLock<Mutex<HashMap<u64, (u64, tokio::time::Instant)>>> =
        LazyLock::new(Mutex::default);

    pub fn pin(channel: u64, start_ms: u64) {
        let at = (start_ms, tokio::time::Instant::now());
        CLOCKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(channel, at);
    }

    pub(super) fn now(channel: u64) -> Option<u64> {
        let clocks = CLOCKS.lock().unwrap_or_else(|e| e.into_inner());
        let (start, at) = clocks.get(&channel)?;
        Some(start + at.elapsed().as_millis() as u64)
    }
}
