//! A Busy-held front no read proved ready gets the owner's fixed deadline and the drive's timer
//! for it, so the hold ends at that due even when no look ever clears. Under the staged pre-key
//! hold policy a start waiting before any reserve has its delay clock judged here, by its cause.
use std::sync::Arc;

use super::super::drive::{Drive, Front, arm_deadline};
use crate::services::claude_tui::busy_inject::Screen;
use crate::services::claude_tui::owner_input::pre_key_hold_enabled;
use crate::services::turn_orchestrator::ChannelMailboxHandle;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StartHold {
    Observed(Screen),
    RecoveringRow,
}

impl From<Screen> for StartHold {
    fn from(screen: Screen) -> Self {
        Self::Observed(screen)
    }
}

/// Judges the delay clock of a start that waits before any reserve by the read that held it: a
/// verified active turn ends the original's episode, any other read keeps it on a recorded hold.
pub async fn start_clock(
    mailbox: &ChannelMailboxHandle,
    channel: u64,
    front: &Front,
    cause: StartHold,
) {
    if !pre_key_hold_enabled(channel) {
        return;
    }
    let (front, now) = (
        front.clone(),
        chrono::Utc::now().timestamp_millis().max(0) as u64,
    );
    let judged = mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("V2 not adopted")?;
        match cause {
            StartHold::RecoveringRow | StartHold::Observed(Screen::ActiveTurn) => {
                owner.end_episode_for_turn(&front)
            }
            StartHold::Observed(_) => owner.keep_episode(&front, now),
        }
    });
    if let Err(error) = judged.await {
        tracing::warn!(channel_id = channel, %error, "start wait clock not judged");
    }
}

/// The same judgement for a claimed start's late read, made from its blocking turn thread.
pub fn start_clock_blocking(
    mailbox: &ChannelMailboxHandle,
    channel: u64,
    front: &Front,
    cause: Screen,
) {
    if pre_key_hold_enabled(channel) {
        tokio::runtime::Handle::current().block_on(start_clock(
            mailbox,
            channel,
            front,
            cause.into(),
        ));
    }
}

/// Why the owner holds the front: Busy admission read neither a busy turn nor an idle proof.
const CAUSE: &str = "busy_readiness_unproven";

/// Records the owner's deadline for `front`, kept if one is set, and arms the drive's timer.
pub async fn hold(drive: Arc<Drive>, front: &Front) {
    let (front, now) = (
        front.clone(),
        chrono::Utc::now().timestamp_millis().max(0) as u64,
    );
    let held = drive.mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("V2 not adopted")?;
        owner.hold_readiness(&front, CAUSE, now).map(drop)
    });
    match held.await {
        Ok(()) => arm_deadline(drive),
        Err(error) => {
            tracing::warn!(channel_id = drive.channel, %error, "readiness hold has no deadline")
        }
    }
}

/// Why the owner holds the front: the pane is not proven gone, so its identity is read again.
#[cfg(unix)]
const IDENTITY_CAUSE: &str = "busy_identity_unproven";

/// Holds `front` while its pane identity is read again, under the same deadline as above.
#[cfg(unix)]
pub async fn hold_identity(drive: Arc<Drive>, front: &Front) {
    let (front, now) = (
        front.clone(),
        chrono::Utc::now().timestamp_millis().max(0) as u64,
    );
    let held = drive.mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("V2 not adopted")?;
        owner.hold_identity(&front, IDENTITY_CAUSE, now).map(drop)
    });
    match held.await {
        Ok(()) => arm_deadline(drive),
        Err(error) => {
            tracing::warn!(channel_id = drive.channel, %error, "identity hold has no deadline")
        }
    }
}
