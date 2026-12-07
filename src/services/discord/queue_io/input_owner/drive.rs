//! The owner's execution entry: one drive per channel grants the owner's unattempted front, hands
//! it to a turn and, once that local transaction settled, takes the next front.
#![cfg(unix)]
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use tokio::time::Instant;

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

/// The runtime's hold check, connected by the intake owner.
pub struct HoldBoundHooks {
    pub sync_front: fn(u64, &ChannelMailboxHandle, Option<&Front>),
    pub due: fn(&Drive) -> Option<Instant>,
    pub check: fn(Arc<Drive>) -> Pin<Box<dyn Future<Output = ()> + Send>>,
}

static HOLD_BOUND: OnceLock<HoldBoundHooks> = OnceLock::new();

pub fn install_hold_bound(hooks: HoldBoundHooks) {
    HOLD_BOUND.get_or_init(|| hooks);
}

struct Lane {
    mailbox: ChannelMailboxHandle,
    running: AtomicBool,
    again: AtomicBool,
    /// The settle deadline already awaited; an earlier one replaces it.
    armed: Mutex<Option<Deadline>>,
}

type Lanes = HashMap<u64, Vec<Weak<Lane>>>;
static LANES: OnceLock<Mutex<Lanes>> = OnceLock::new();

fn lane(drive: &Drive) -> Arc<Lane> {
    let mut lanes = LANES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    lanes.retain(|_, actors| {
        actors.retain(|lane| lane.strong_count() > 0);
        !actors.is_empty()
    });
    let actors = lanes.entry(drive.channel).or_default();
    if let Some(lane) = actors
        .iter()
        .filter_map(Weak::upgrade)
        .find(|lane| lane.mailbox.same_actor(&drive.mailbox))
    {
        return lane;
    }
    let lane = Arc::new(Lane {
        mailbox: drive.mailbox.clone(),
        running: AtomicBool::new(false),
        again: AtomicBool::new(false),
        armed: Mutex::new(None),
    });
    actors.push(Arc::downgrade(&lane));
    lane
}

#[cfg(any(test, feature = "test-support"))]
pub fn running_for_test(channel: u64) -> bool {
    LANES.get().is_some_and(|lanes| {
        let lanes = lanes.lock().unwrap_or_else(|error| error.into_inner());
        lanes.get(&channel).is_some_and(|actors| {
            actors
                .iter()
                .filter_map(Weak::upgrade)
                .any(|lane| lane.running.load(Ordering::SeqCst))
        })
    })
}

/// Starts the channel's drive unless one runs; a running drive looks at the front once more.
pub fn wake(drive: Arc<Drive>) {
    crate::services::tui_o::store::wake_writer(drive.channel);
    let lane = lane(&drive);
    lane.again.store(true, Ordering::SeqCst);
    if !lane.running.swap(true, Ordering::SeqCst) {
        tokio::spawn(run(lane, drive));
    }
}

async fn run(lane: Arc<Lane>, drive: Arc<Drive>) {
    loop {
        lane.again.store(false, Ordering::SeqCst);
        let mut stalled = false;
        while let Some((front, timed)) = grant(&drive, stalled).await {
            let message = front.1.message_id;
            let judged = front.clone();
            // Delay notices and eligible caps are due even while the handoff waits.
            if timed {
                arm_deadline(drive.clone());
            }
            let timing = crate::logging::intake_timing::span_for(message);
            crate::logging::intake_timing::mark_message(
                message,
                crate::logging::intake_timing::Stage::Front,
            );
            let result = tracing::Instrument::instrument((drive.handoff)(front), timing).await;
            let mut is_held = result.is_err() && held(&drive, message).await;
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
                Err(error) if is_held => Some(hold_once::Episode::of(
                    &drive.mailbox,
                    drive.channel,
                    &judged,
                    error,
                )),
                _ => None,
            };
            let repeated = hold_once::record(drive.channel, episode) == Change::Repeated;
            if let Err(error) = &result
                && !repeated
            {
                tracing::warn!(channel_id = drive.channel, %error, "owner front not delivered");
            }
            // A front refused before any key for a reason a later look may clear waits for a real
            // wake (a turn boundary, new input, its pane's screen recovering) or its retry due.
            // The same hold keeps the watch it has; its new probe is read once that watch ends.
            if is_held {
                super::held_watch::rewatch(drive.clone(), message, repeated);
                break;
            }
            crate::logging::intake_timing::finish_message(message, &result);
            stalled = result.is_err();
        }
        if let Some(settled) = &drive.settled {
            settled().await;
        }
        lane.running.store(false, Ordering::SeqCst);
        // A wake that landed after the last look starts the loop again here, never twice.
        if !lane.again.load(Ordering::SeqCst) || lane.running.swap(true, Ordering::SeqCst) {
            settle_at_deadline(lane, drive, true, None);
            return;
        }
    }
}

/// Arms the owner's next settle deadline for a hold that no drive pass ended.
pub(crate) fn arm_deadline(drive: Arc<Drive>) {
    settle_at_deadline(lane(&drive), drive, true, None);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Deadline {
    Owner(u64),
    HoldBound(Instant),
}

impl Deadline {
    fn instant(self, now: Instant, wall_ms: u64) -> Instant {
        match self {
            Self::Owner(at) => now + Duration::from_millis(at.saturating_sub(wall_ms)),
            Self::HoldBound(at) => at,
        }
    }
}

/// Wait for the earlier queue or hold deadline. Failed queue ticks retry after a delay.
/// Queue settlement wakes the drive directly, while hold release wakes it through the finalizer.
fn settle_at_deadline(
    lane: Arc<Lane>,
    drive: Arc<Drive>,
    include_owner: bool,
    retry_at: Option<u64>,
) {
    tokio::spawn(async move {
        let staged = staged(&drive);
        let notices = staged && drive.notice.is_some();
        let owner = if let Some(at) = retry_at {
            Some(Deadline::Owner(at))
        } else if include_owner {
            super::recovery::settle_due(&drive.mailbox, notices)
                .await
                .ok()
                .flatten()
                .map(Deadline::Owner)
        } else {
            None
        };
        let hooks = HOLD_BOUND.get();
        let bound = hooks
            .and_then(|hooks| (hooks.due)(&drive))
            .map(Deadline::HoldBound);
        let (now, wall) = (Instant::now(), wall_ms(drive.channel));
        let Some(deadline) = owner
            .into_iter()
            .chain(bound)
            .min_by_key(|due| due.instant(now, wall))
        else {
            return;
        };
        let instant = deadline.instant(now, wall);
        {
            let mut armed = lane.armed.lock().unwrap_or_else(|e| e.into_inner());
            if armed.is_some_and(|at| at == deadline || at.instant(now, wall) <= instant) {
                return;
            }
            *armed = Some(deadline);
        }
        tokio::time::sleep_until(instant).await;
        if *lane.armed.lock().unwrap_or_else(|e| e.into_inner()) != Some(deadline) {
            return;
        }
        let at = wall_ms(drive.channel);
        let ticked = match deadline {
            Deadline::Owner(_) => Some(
                drive
                    .mailbox
                    .v2_request(move |slot| {
                        let owner = slot.as_mut().ok_or("V2 not adopted")?;
                        owner.tick(at)?;
                        if notices {
                            owner.claim_hold_notice(at)
                        } else {
                            Ok(None)
                        }
                    })
                    .await,
            ),
            Deadline::HoldBound(_) => {
                if let Some(hooks) = hooks {
                    (hooks.check)(drive.clone()).await;
                }
                None
            }
        };
        {
            let mut armed = lane.armed.lock().unwrap_or_else(|e| e.into_inner());
            if *armed == Some(deadline) {
                *armed = None;
            }
        }
        match ticked {
            Some(Ok(claimed)) => {
                if let Some(claimed) = claimed {
                    super::delay_notice::spawn(drive.clone(), claimed);
                }
                if staged {
                    arm_deadline(drive.clone());
                }
                wake(drive);
            }
            Some(Err(error)) => {
                tracing::warn!(channel_id = drive.channel, %error, "owner deadline unsettled");
                let retry = at.saturating_add(TICK_RETRY_MS);
                settle_at_deadline(lane, drive, false, Some(retry));
            }
            None => settle_at_deadline(lane, drive, true, retry_at),
        }
    });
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
    let (channel, mailbox) = (drive.channel, drive.mailbox.clone());
    let granted = drive
        .mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            let front = owner.front();
            if let Some(hooks) = HOLD_BOUND.get() {
                (hooks.sync_front)(channel, &mailbox, front.as_ref());
            }
            if stalled && owner.front_outstanding() {
                return Ok(None);
            }
            // A front in an armed retry wait waits for its due or a read of its cause.
            if let Some(front) = &front
                && !owner.grant_front(front)?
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
