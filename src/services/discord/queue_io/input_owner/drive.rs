//! The owner's execution entry: one drive per channel grants the owner's unattempted front, hands
//! it to a turn and, once that local transaction settled, takes the next front.
#![cfg(unix)]
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, Weak};
use std::time::Duration;

use crate::logging::observation::{Change, Observations};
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
    running: AtomicBool,
    again: AtomicBool,
    /// The settle deadline already awaited; an earlier one replaces it.
    armed: Mutex<Option<u64>>,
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

/// Starts the channel's drive unless one runs; a running drive looks at the front once more.
pub fn wake(drive: Arc<Drive>) {
    crate::services::tui_o::store::wake_writer(drive.channel);
    let lane = lane(drive.channel);
    lane.again.store(true, Ordering::SeqCst);
    if !lane.running.swap(true, Ordering::SeqCst) {
        tokio::spawn(run(lane, drive));
    }
}

#[derive(PartialEq)]
struct HeldFront {
    message: u64,
    queued_generation: u64,
    ticket: Option<String>,
    reason: String,
}

async fn run(lane: Arc<Lane>, drive: Arc<Drive>) {
    // Separate wakes may run on different lanes after the last strong reference is dropped.
    static HELD_FRONTS: LazyLock<Observations<u64, Option<HeldFront>>> =
        LazyLock::new(Observations::default);
    loop {
        lane.again.store(false, Ordering::SeqCst);
        let mut stalled = false;
        while let Some((front, timed)) = grant(&drive, stalled).await {
            let message = front.1.message_id;
            let queued_generation = front.1.queued_generation;
            let ticket = front.0.clone();
            // Delay notices and eligible caps are due even while the handoff waits.
            if timed {
                arm_deadline(drive.clone());
            }
            let timing = crate::logging::intake_timing::span_for(message);
            crate::logging::intake_timing::mark_message(
                message,
                crate::logging::intake_timing::Stage::Front,
            );
            let result =
                tracing::Instrument::instrument((drive.handoff)(front.clone()), timing).await;
            let mut is_held = result.is_err() && held(&drive, message).await;
            if !is_held
                && let Err(error) = &result
                && error.starts_with("NotSent(")
            {
                let retry = error == crate::domain::retry_wait::IDLE_UNOBSERVED;
                if timed || retry {
                    let now = wall_ms(drive.channel);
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
            let observation = match &result {
                Err(reason) if is_held => Some(HeldFront {
                    message,
                    queued_generation,
                    ticket,
                    reason: reason.clone(),
                }),
                _ => None,
            };
            let change = HELD_FRONTS.record(drive.channel, observation);
            if let Err(error) = &result
                && (!is_held || change != Change::Repeated)
            {
                tracing::warn!(channel_id = drive.channel, %error, "owner front not delivered");
            }
            // A front refused before any key for a reason a later look may clear waits for a real
            // wake (a turn boundary, new input, its pane's screen recovering) or its retry due.
            if is_held {
                super::held_watch::watch(drive.clone(), message);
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
            settle_at_deadline(lane, drive);
            return;
        }
    }
}

/// Arms the owner's next settle deadline for a hold that no drive pass ended.
pub(crate) fn arm_deadline(drive: Arc<Drive>) {
    settle_at_deadline(lane(drive.channel), drive);
}

/// The owner's next deadline (head window, readiness due, delay notice) is awaited once, never
/// polled. A failed tick retries after a delay so a pending deadline still takes effect.
fn settle_at_deadline(lane: Arc<Lane>, drive: Arc<Drive>) {
    tokio::spawn(async move {
        let staged = staged(&drive);
        let notices = staged && drive.notice.is_some();
        let now = || wall_ms(drive.channel);
        let Ok(Some(mut due)) = super::recovery::settle_due(&drive.mailbox, notices).await else {
            return;
        };
        let armed = |lane: &Lane| *lane.armed.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            {
                let mut armed = lane.armed.lock().unwrap_or_else(|e| e.into_inner());
                if armed.is_some_and(|at| at <= due) {
                    return;
                }
                *armed = Some(due);
            }
            tokio::time::sleep(Duration::from_millis(due.saturating_sub(now()))).await;
            // An earlier deadline replaced this one; its tick and wake re-arm whatever is due next.
            if armed(&lane) != Some(due) {
                return;
            }
            let at = now();
            let ticked = drive.mailbox.v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("V2 not adopted")?;
                owner.tick(at)?;
                match notices {
                    true => owner.claim_hold_notice(at),
                    false => Ok(None),
                }
            });
            let ticked = ticked.await;
            *lane.armed.lock().unwrap_or_else(|e| e.into_inner()) = None;
            match ticked {
                Ok(claimed) => {
                    if let Some(claimed) = claimed {
                        super::delay_notice::spawn(drive.clone(), claimed);
                    }
                    // A pass waiting on its handoff only takes `again`; the next due is armed here.
                    if staged {
                        arm_deadline(drive.clone());
                    }
                    wake(drive);
                    return;
                }
                Err(error) => {
                    tracing::warn!(channel_id = drive.channel, %error, "owner deadline unsettled");
                    due = at.saturating_add(TICK_RETRY_MS);
                }
            }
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

/// Pins a test channel's owner wall clock to the paused Tokio clock, from `start_ms`.
#[cfg(any(test, feature = "test-support"))]
pub mod test_clock {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};

    use tokio::sync::{mpsc, watch};

    enum Clock {
        Tokio(u64, tokio::time::Instant),
        Manual {
            now: watch::Receiver<u64>,
            deadlines: mpsc::UnboundedSender<u64>,
        },
    }

    static CLOCKS: LazyLock<Mutex<HashMap<u64, Clock>>> = LazyLock::new(Mutex::default);

    pub fn pin(channel: u64, start_ms: u64) {
        let at = Clock::Tokio(start_ms, tokio::time::Instant::now());
        CLOCKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(channel, at);
    }

    pub(super) fn now(channel: u64) -> Option<u64> {
        let clocks = CLOCKS.lock().unwrap_or_else(|e| e.into_inner());
        let Clock::Tokio(start, at) = clocks.get(&channel)? else {
            return None;
        };
        Some(start + at.elapsed().as_millis() as u64)
    }

    pub(in crate::services::discord::queue_io::input_owner) fn manual_now(
        channel: u64,
    ) -> Option<u64> {
        let clocks = CLOCKS.lock().unwrap_or_else(|e| e.into_inner());
        let Clock::Manual { now, .. } = clocks.get(&channel)? else {
            return None;
        };
        Some(*now.borrow())
    }

    pub struct Manual {
        channel: u64,
        now: watch::Sender<u64>,
        pub deadlines: mpsc::UnboundedReceiver<u64>,
    }

    impl Manual {
        pub fn advance_to(&self, now: u64) {
            self.now.send_replace(now);
        }
    }

    impl Drop for Manual {
        fn drop(&mut self) {
            CLOCKS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.channel);
        }
    }

    pub fn manual(channel: u64, start: u64) -> Manual {
        let (now, reader) = watch::channel(start);
        let (deadlines, receiver) = mpsc::unbounded_channel();
        let clock = Clock::Manual {
            now: reader,
            deadlines,
        };
        let previous = CLOCKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(channel, clock);
        assert!(previous.is_none(), "clock already installed for {channel}");
        Manual {
            channel,
            now,
            deadlines: receiver,
        }
    }

    pub(in crate::services::discord::queue_io::input_owner) fn wait_until(
        channel: u64,
        deadline: u64,
    ) -> Option<impl Future<Output = ()>> {
        let clocks = CLOCKS.lock().unwrap_or_else(|e| e.into_inner());
        let Clock::Manual { now, deadlines } = clocks.get(&channel)? else {
            return None;
        };
        let (mut now, deadlines) = (now.clone(), deadlines.clone());
        Some(async move {
            let _ = deadlines.send(deadline);
            let _ = now.wait_for(|now| *now >= deadline).await;
        })
    }
}
