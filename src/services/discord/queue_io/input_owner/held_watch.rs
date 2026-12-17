//! A front held by its pane's screen or by a cause a read can see (a lock, a buffer load, the
//! transcript) is watched only through that read: the first that clears wakes the drive once.
#![cfg(unix)]
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use super::drive::{Drive, arm_deadline, wake, wall_ms};
use crate::services::claude_tui::busy_inject::Screen;
use crate::services::turn_orchestrator::ChannelMailboxHandle;
use crate::services::turn_orchestrator::queued_head::v2::hold_notice::ModalWait;

#[path = "held_watch/readiness.rs"]
pub mod readiness;

/// One read of the refusing pane or of the cause that refused it.
pub type ScreenProbe = Box<dyn FnMut() -> Screen + Send>;

/// A held pane is read this often; each read is a few bounded tmux queries and no handoff.
const LOOK: Duration = Duration::from_secs(2);
const WARN_AFTER: Duration = Duration::from_secs(120);

struct WatchStats {
    started: tokio::time::Instant,
    modal: Option<Arc<ModalWait>>,
    probe_count: u64,
    probe_elapsed: Duration,
    warned: bool,
}

impl WatchStats {
    fn new() -> Self {
        Self {
            started: tokio::time::Instant::now(),
            modal: None,
            probe_count: 0,
            probe_elapsed: Duration::ZERO,
            warned: false,
        }
    }

    fn observe_modal(&mut self, channel: u64, read: Option<Screen>) -> bool {
        let Some(Screen::Modal {
            branch,
            matched_line,
        }) = read
        else {
            return self.modal.take().is_some();
        };
        if self
            .modal
            .as_ref()
            .is_some_and(|wait| (wait.branch, wait.matched_line) == (branch, matched_line))
        {
            return false;
        }
        let now = wall_ms(channel);
        let since = match &self.modal {
            Some(wait) => wait.since,
            None if self.probe_count == 0 => {
                now.saturating_sub(self.started.elapsed().as_millis() as u64)
            }
            None => now,
        };
        self.modal = Some(Arc::new(ModalWait {
            since,
            branch,
            matched_line,
        }));
        true
    }
}

#[derive(Default)]
struct Watch {
    /// The probe the last refusal left, until the drive names the front it held.
    armed: Option<ScreenProbe>,
    /// The watched hold: its generation, front message and probe (out while a read runs).
    generation: u64,
    message: u64,
    queued_generation: Option<u64>,
    probe: Option<ScreenProbe>,
    /// The newest probe of the same hold, read once the watched probe ends.
    spare: Option<ScreenProbe>,
    stats: Option<WatchStats>,
    actor: Option<ChannelMailboxHandle>,
    runner: Option<(u64, tokio::task::AbortHandle)>,
    warn_long: bool,
    #[cfg(any(test, feature = "test-support"))]
    completion: Option<tokio::sync::oneshot::Sender<Observation>>,
}

impl Watch {
    fn warn_if_long(&mut self, channel: u64) {
        if self.warn_long
            && let Some(stats) = &mut self.stats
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
    let mut all = watches();
    let watch = all.entry(drive.channel).or_default();
    watch.completion = Some(sender);
    let generation = start_watch(drive.clone(), watch, message, None, false);
    if generation == 0 {
        tokio::spawn(async move {
            if readiness_refused(&drive, message, None).await {
                let mut all = watches();
                if all
                    .get(&drive.channel)
                    .is_some_and(|watch| watch.generation == 0 && watch.armed.is_none())
                    && let Some(mut watch) = all.remove(&drive.channel)
                {
                    watch.complete(message, None, Verdict::Wake);
                }
            }
        });
    }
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
            .filter(|watch| watch.runner.is_some())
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

pub(super) fn covers(drive: &Drive, (message, queued_generation): (u64, u64)) -> bool {
    watches().get(&drive.channel).is_some_and(|watch| {
        watch.runner.is_some()
            && watch
                .actor
                .as_ref()
                .is_some_and(|actor| actor.same_actor(&drive.mailbox))
            && watch.message == message
            && watch
                .queued_generation
                .is_none_or(|generation| generation == queued_generation)
    })
}

/// Whether a refusal left `channel` a probe no drive has taken yet.
#[cfg(any(test, feature = "test-support"))]
pub fn armed(channel: u64) -> bool {
    watches().get(&channel).is_some_and(|w| w.armed.is_some())
}

#[cfg(any(test, feature = "test-support"))]
pub fn has_watch(channel: u64) -> bool {
    watches().get(&channel).is_some_and(|watch| {
        watch.armed.is_some() || watch.probe.is_some() || watch.runner.is_some()
    })
}

/// Leaves the probe of the pane that just refused `channel`'s front, for the drive to watch.
pub fn arm(channel: u64, probe: ScreenProbe) {
    watches().entry(channel).or_default().armed = Some(probe);
}

fn next_generation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(super) async fn readiness_refused(
    drive: &Drive,
    message: u64,
    generation: Option<u64>,
) -> bool {
    drive
        .mailbox
        .v2_request(move |slot| {
            Ok(slot
                .as_ref()
                .is_some_and(|owner| owner.readiness_refused(message, generation)))
        })
        .await
        .unwrap_or(false)
}

fn take_watch(drive: &Drive) -> Option<Watch> {
    let mut all = watches();
    if all.get(&drive.channel).is_some_and(|watch| {
        watch
            .actor
            .as_ref()
            .is_none_or(|actor| actor.same_actor(&drive.mailbox))
    }) && let Some(mut watch) = all.remove(&drive.channel)
    {
        if let Some((_, task)) = watch.runner.take() {
            task.abort();
        }
        return Some(watch);
    }
    None
}

pub(super) fn discard(drive: &Drive, verdict: Verdict) {
    if let Some(mut watch) = take_watch(drive) {
        watch.finish_stats(
            drive.channel,
            if verdict == Verdict::Wake {
                "wake"
            } else {
                "front_left"
            },
        );
        #[cfg(any(test, feature = "test-support"))]
        watch.complete(watch.message, None, verdict);
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Watch {
    fn complete(&mut self, message: u64, read: Option<Screen>, verdict: Verdict) {
        if let Some(completion) = self.completion.take() {
            let _ = completion.send(Observation {
                generation: self.generation,
                message,
                read,
                verdict,
            });
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn discard_for_test(drive: &Drive) {
    discard(drive, Verdict::End);
}

/// Watches the pane that held `message` until its screen would submit, then wakes the drive once.
pub fn watch(drive: Arc<Drive>, message: u64) {
    start(drive, message, None, false);
}

/// Keeps a repeated hold's watch and leaves the latest probe as its spare.
pub(super) fn rewatch(
    drive: Arc<Drive>,
    (message, queued_generation): (u64, u64),
    same_hold: bool,
) {
    start(drive, message, Some(queued_generation), same_hold);
}

fn start(drive: Arc<Drive>, message: u64, queued_generation: Option<u64>, same_hold: bool) -> u64 {
    let mut all = watches();
    let Some(watch) = all.get_mut(&drive.channel) else {
        return 0;
    };
    start_watch(drive, watch, message, queued_generation, same_hold)
}

fn start_watch(
    drive: Arc<Drive>,
    watch: &mut Watch,
    message: u64,
    queued_generation: Option<u64>,
    same_hold: bool,
) -> u64 {
    if drive.mailbox.is_closed() || drive.mailbox.recovery_done().is_retired() {
        return 0;
    }
    let Some(probe) = watch.armed.take() else {
        return watch.generation;
    };
    if watch
        .actor
        .as_ref()
        .is_some_and(|actor| actor.same_actor(&drive.mailbox))
    {
        if same_hold
            && watch.runner.is_some()
            && watch.message == message
            && watch
                .queued_generation
                .is_none_or(|active| Some(active) == queued_generation)
        {
            watch.queued_generation = queued_generation;
            watch.spare = Some(probe);
            return watch.generation;
        }
    } else {
        if let Some((_, task)) = watch.runner.take() {
            task.abort();
        }
        watch.actor = Some(drive.mailbox.clone());
    }
    watch.spare = None;
    watch.finish_stats(drive.channel, "replaced");
    watch.generation = next_generation();
    watch.stats = Some(WatchStats::new());
    watch.warn_long = queued_generation.is_none();
    watch.message = message;
    watch.queued_generation = queued_generation;
    watch.probe = Some(probe);
    if watch.runner.is_none() {
        let runner = watch.generation;
        watch.runner = Some((
            runner,
            tokio::spawn(run_watch(drive, runner)).abort_handle(),
        ));
    }
    watch.generation
}

async fn run_watch(drive: Arc<Drive>, runner: u64) {
    let channel = drive.channel;
    let mut last = None;
    let drive_owned = loop {
        tokio::select! {
            _ = tokio::time::sleep(LOOK) => {}
            _ = drive.mailbox.recovery_done().wait_for_retirement() => {
                discard(&drive, Verdict::End);
                return;
            }
        }
        let taken = {
            let mut all = watches();
            let Some(watch) = all.get_mut(&channel).filter(|watch| {
                watch
                    .runner
                    .as_ref()
                    .is_some_and(|(active, _)| *active == runner)
            }) else {
                return;
            };
            (watch.generation, watch.message, watch.probe.take())
        };
        let (generation, message, Some(mut probe)) = taken else {
            return;
        };
        let read = tokio::task::spawn_blocking(move || {
            let started = std::time::Instant::now();
            (probe(), probe, started.elapsed())
        })
        .await;
        let (read, probe, elapsed) = read.map_or((None, None, None), |(read, probe, elapsed)| {
            (Some(read), Some(probe), Some(elapsed))
        });
        // A failed read opens a clock after a second unreadable look or a gone pane.
        let unproven = matches!(read, Some(Screen::Unknown | Screen::Gone))
            && last == Some((generation, Some(Screen::Unknown)));
        last = Some((generation, read));
        let observed = observe_front(&drive, generation, message, read, unproven).await;
        let look = verdict(read, observed);
        let mut all = watches();
        let Some(watch) = all.get_mut(&channel).filter(|watch| {
            watch
                .runner
                .as_ref()
                .is_some_and(|(active, _)| *active == runner)
        }) else {
            return;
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
                watch.generation = next_generation();
                watch.stats = Some(WatchStats::new());
                watch.probe = watch.spare.take();
            }
            Verdict::End | Verdict::Wake => {
                let waking = look == Verdict::Wake;
                let drive_owned = watch.queued_generation.is_some();
                watch.spare = None;
                watch.finish_stats(channel, if waking { "wake" } else { "end" });
                watch.runner = None;
                if watch.armed.is_none() {
                    all.remove(&channel);
                }
                if waking {
                    break drive_owned;
                }
                return;
            }
        }
    };
    if drive_owned {
        let mailbox = drive.mailbox.clone();
        let _ = mailbox
            .v2_request(move |slot| {
                if slot
                    .as_ref()
                    .and_then(|owner| owner.drive_state(false))
                    .is_some()
                {
                    wake(drive);
                }
                Ok(())
            })
            .await;
    } else {
        wake(drive);
    }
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
        let staged = crate::services::claude_tui::owner_input::pre_key_hold_enabled(channel);
        let changed = {
            let mut all = watches();
            let Some(stats) = all
                .get_mut(&channel)
                .filter(|watch| {
                    watch.generation == generation
                        && watch
                            .queued_generation
                            .is_none_or(|queued| queued == front.1.queued_generation)
                })
                .and_then(|watch| watch.stats.as_mut())
            else {
                return Ok((false, false, false));
            };
            let changed = stats.observe_modal(channel, read.filter(|_| staged));
            if let Some(wait) = &stats.modal {
                if changed {
                    owner.watch_modal(&front, wait);
                }
                return Ok((true, changed, false));
            }
            changed
        };
        if changed {
            owner.end_modal(&front)?;
        }
        if staged {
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
        Ok((true, changed, cold_ready))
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
