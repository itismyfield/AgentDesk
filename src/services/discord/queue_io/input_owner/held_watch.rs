//! A front held by its pane's screen or by a cause a read can see (a lock, a buffer load, the
//! transcript) is watched only through that read: the first that clears wakes the drive once.
#![cfg(unix)]
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use super::drive::{Drive, arm_deadline, wake, wall_ms};
use crate::services::claude_tui::busy_inject::Screen;

#[path = "held_watch/readiness.rs"]
pub mod readiness;

/// One read of the refusing pane or of the cause that refused it.
pub type ScreenProbe = Box<dyn FnMut() -> Screen + Send>;

/// A held pane is read this often; each read is a few bounded tmux queries and no handoff.
const LOOK: Duration = Duration::from_secs(2);
const WARN_AFTER: Duration = Duration::from_secs(120);

struct WatchStats {
    started: tokio::time::Instant,
    probe_count: u64,
    probe_elapsed: Duration,
    warned: bool,
}

impl WatchStats {
    fn new() -> Self {
        Self {
            started: tokio::time::Instant::now(),
            probe_count: 0,
            probe_elapsed: Duration::ZERO,
            warned: false,
        }
    }
}

#[derive(Default)]
struct Watch {
    /// The probe the last refusal left, until the drive names the front it held.
    armed: Option<ScreenProbe>,
    /// The watched hold: its generation, front message and probe (out while a read runs).
    generation: u64,
    message: u64,
    probe: Option<ScreenProbe>,
    /// The newest probe of the same hold, read once the watched probe ends.
    spare: Option<ScreenProbe>,
    stats: Option<WatchStats>,
    running: bool,
    #[cfg(any(test, feature = "test-support"))]
    completion: Option<tokio::sync::oneshot::Sender<Observation>>,
}

impl Watch {
    fn warn_if_long(&mut self, channel: u64) {
        if let Some(stats) = &mut self.stats
            && !stats.warned
            && stats.started.elapsed() >= WARN_AFTER
        {
            stats.warned = true;
            tracing::warn!(
                channel_id = channel,
                message_id = self.message,
                generation = self.generation,
                held_ms = stats.started.elapsed().as_millis() as u64,
                "held watch reached 120 seconds"
            );
        }
    }

    fn finish_stats(&mut self, channel: u64, reason: &'static str) {
        self.warn_if_long(channel);
        if let Some(stats) = self.stats.take() {
            tracing::info!(
                channel_id = channel,
                message_id = self.message,
                generation = self.generation,
                held_ms = stats.started.elapsed().as_millis() as u64,
                probe_count = stats.probe_count,
                probe_elapsed_us = stats.probe_elapsed.as_micros() as u64,
                reason,
                "held watch ended"
            );
        }
    }
}

/// What one look decides for the hold it read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verdict {
    Wake,
    Keep,
    End,
}

#[cfg(any(test, feature = "test-support"))]
pub struct Observation {
    pub generation: u64,
    pub message: u64,
    pub read: Option<Screen>,
    pub verdict: Verdict,
}

#[cfg(any(test, feature = "test-support"))]
pub fn watch_observed(
    drive: Arc<Drive>,
    message: u64,
) -> (u64, tokio::sync::oneshot::Receiver<Observation>) {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let generation = {
        let mut all = watches();
        let watch = all.entry(drive.channel).or_default();
        watch.completion = Some(sender);
        watch.generation + u64::from(!watch.running || watch.armed.is_some())
    };
    watch(drive, message);
    (generation, receiver)
}

/// Advances the paused clock through one look of a watch the drive already started.
#[cfg(any(test, feature = "test-support"))]
pub async fn advance_to_next_look(channel: u64) -> Observation {
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};

    let (sender, receiver) = tokio::sync::oneshot::channel();
    {
        let mut all = watches();
        let watch = all
            .get_mut(&channel)
            .filter(|watch| watch.running)
            .expect("the drive has a running held watch");
        assert!(watch.completion.replace(sender).is_none());
    }
    tokio::time::advance(LOOK).await;
    await_within(receiver, WAIT_CAP)
        .await
        .expect("the running watch reports its look")
}

/// A missing probe result or gone pane ends the watch. If the front moved, wake the drive once
/// so it judges the current front. Otherwise keep watching until the same front reads ready.
fn verdict(read: Option<Screen>, leads: Result<bool, String>) -> Verdict {
    match (read, leads) {
        (None | Some(Screen::Gone), _) => Verdict::End,
        (_, Ok(false)) | (Some(Screen::Ready), Ok(true)) => Verdict::Wake,
        _ => Verdict::Keep,
    }
}

fn watches() -> MutexGuard<'static, HashMap<u64, Watch>> {
    static WATCHES: LazyLock<Mutex<HashMap<u64, Watch>>> = LazyLock::new(Default::default);
    WATCHES.lock().unwrap_or_else(|error| error.into_inner())
}

/// Whether a refusal left `channel` a probe no drive has taken yet.
#[cfg(any(test, feature = "test-support"))]
pub fn armed(channel: u64) -> bool {
    watches().get(&channel).is_some_and(|w| w.armed.is_some())
}

#[cfg(any(test, feature = "test-support"))]
pub fn has_watch(channel: u64) -> bool {
    watches()
        .get(&channel)
        .is_some_and(|watch| watch.armed.is_some() || watch.probe.is_some() || watch.running)
}

/// Leaves the probe of the pane that just refused `channel`'s front, for the drive to watch.
pub fn arm(channel: u64, probe: ScreenProbe) {
    watches().entry(channel).or_default().armed = Some(probe);
}

/// Watches the pane that held `message` until its screen would submit, then wakes the drive once.
/// One task runs per channel; a newer hold replaces the one it watches, never ending with it.
pub fn watch(drive: Arc<Drive>, message: u64) {
    rewatch(drive, message, false);
}

/// As [`watch`], except that a re-judgement of the same hold keeps the live watch of `message`
/// and leaves the new probe as its spare, taken over if that watch ends; decided under one lock.
pub fn rewatch(drive: Arc<Drive>, message: u64, same_hold: bool) {
    {
        let mut all = watches();
        let Some(watch) = all.get_mut(&drive.channel) else {
            return;
        };
        let Some(probe) = watch.armed.take() else {
            return;
        };
        if same_hold && watch.running && watch.message == message {
            watch.spare = Some(probe);
            return;
        }
        watch.spare = None;
        watch.finish_stats(drive.channel, "replaced");
        watch.generation += 1;
        watch.stats = Some(WatchStats::new());
        (watch.message, watch.probe) = (message, Some(probe));
        if std::mem::replace(&mut watch.running, true) {
            return;
        }
    }
    tokio::spawn(async move {
        let channel = drive.channel;
        let mut last = None;
        loop {
            tokio::time::sleep(LOOK).await;
            let taken = watches()
                .get_mut(&channel)
                .map(|w| (w.generation, w.message, w.probe.take()));
            let Some((generation, message, Some(mut probe))) = taken else {
                break;
            };
            let read = tokio::task::spawn_blocking(move || {
                // Measure the probe itself, including its blocking reads.
                let started = std::time::Instant::now();
                (probe(), probe, started.elapsed())
            })
            .await;
            let (read, probe, elapsed) = read
                .map_or((None, None, None), |(read, probe, elapsed)| {
                    (Some(read), Some(probe), Some(elapsed))
                });
            // A failed read opens a clock only if the next look is also unreadable or the pane is gone.
            let unproven = matches!(read, Some(Screen::Unknown | Screen::Gone))
                && last == Some((generation, Some(Screen::Unknown)));
            last = Some((generation, read));
            let observed = observe_front(&drive, generation, message, read, unproven).await;
            let look = verdict(read, observed);
            let mut all = watches();
            let Some(watch) = all.get_mut(&channel) else {
                break;
            };
            if watch.generation != generation {
                continue;
            }
            if let (Some(stats), Some(elapsed)) = (&mut watch.stats, elapsed) {
                stats.probe_count += 1;
                stats.probe_elapsed += elapsed;
            }
            #[cfg(any(test, feature = "test-support"))]
            if let Some(completion) = watch.completion.take() {
                let _ = completion.send(Observation {
                    generation,
                    message,
                    read,
                    verdict: look,
                });
            }
            match look {
                Verdict::Keep => {
                    watch.warn_if_long(channel);
                    watch.probe = probe;
                }
                Verdict::End if watch.spare.is_some() => {
                    watch.finish_stats(channel, "end");
                    watch.generation += 1;
                    watch.stats = Some(WatchStats::new());
                    watch.probe = watch.spare.take();
                }
                Verdict::End | Verdict::Wake => {
                    watch.spare = None;
                    let waking = look == Verdict::Wake;
                    watch.finish_stats(channel, if waking { "wake" } else { "end" });
                    watch.running = false;
                    if watch.armed.is_none() {
                        all.remove(&channel);
                    }
                    drop(all);
                    if waking {
                        wake(drive);
                    }
                    return;
                }
            }
        }
        if let Some(watch) = watches().get_mut(&channel) {
            watch.running = false;
        }
    });
}

/// Rechecks the watched front and adjusts its delay clock to the pane's current evidence.
async fn observe_front(
    drive: &Arc<Drive>,
    generation: u64,
    message: u64,
    read: Option<Screen>,
    unproven: bool,
) -> Result<bool, String> {
    let channel = drive.channel;
    let observed = drive.mailbox.v2_request(move |slot| {
        let Some(owner) = slot.as_mut() else {
            return Ok((false, false, false));
        };
        let Some(front) = owner.front().filter(|front| front.1.message_id == message) else {
            return Ok((false, false, false));
        };
        if crate::services::claude_tui::owner_input::pre_key_hold_enabled(channel)
            && watches()
                .get(&channel)
                .is_some_and(|watch| watch.generation == generation)
        {
            match read {
                Some(Screen::ActiveTurn) => owner.end_episode_for_turn(&front)?,
                Some(Screen::Unknown | Screen::Gone)
                    if unproven
                        && (owner.front_hold().is_none() || owner.front_awaits_boot_read()) =>
                {
                    owner.keep_episode(&front, wall_ms(channel))?;
                    return Ok((true, true, false));
                }
                _ => {}
            }
        }
        let cold_ready = read == Some(Screen::Ready)
            && owner
                .front_hold()
                .is_some_and(|hold| hold.cold_pane.is_some());
        Ok((true, false, cold_ready))
    });
    let (leads, arm, cold_ready) = observed.await?;
    if arm {
        arm_deadline(Arc::clone(drive));
    }
    if cold_ready && drive.mailbox.has_active_turn().await != Ok(false) {
        return Err("cold launch still unwinding".into());
    }
    Ok(leads)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_look_rechecks_a_moved_front_and_ends_on_a_gone_pane_or_failed_probe() {
        let failed = || Err("mailbox unreachable".to_string());
        let cases = [
            (Some(Screen::Ready), Ok(true), Verdict::Wake),
            (Some(Screen::Ready), failed(), Verdict::Keep),
            (Some(Screen::Unknown), Ok(true), Verdict::Keep),
            (Some(Screen::Unknown), failed(), Verdict::Keep),
            (Some(Screen::Blocked), Ok(true), Verdict::Keep),
            (Some(Screen::Blocked), failed(), Verdict::Keep),
            (Some(Screen::Ready), Ok(false), Verdict::Wake),
            (Some(Screen::Unknown), Ok(false), Verdict::Wake),
            (Some(Screen::Blocked), Ok(false), Verdict::Wake),
            (Some(Screen::Gone), Ok(false), Verdict::End),
            (None, Ok(false), Verdict::End),
            (Some(Screen::Gone), Ok(true), Verdict::End),
            (Some(Screen::Gone), failed(), Verdict::End),
            (None, Ok(true), Verdict::End),
        ];
        for (read, leads, expected) in cases {
            assert_eq!(verdict(read, leads.clone()), expected, "{read:?} {leads:?}");
        }
    }
}
