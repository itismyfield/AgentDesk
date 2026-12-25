#![cfg(unix)]
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use super::drive::{Drive, WARN_AFTER, arm_deadline, wall_ms};
use crate::services::claude_tui::busy_inject::Screen;
use crate::services::turn_orchestrator::ChannelMailboxHandle;

#[path = "held_watch/readiness.rs"]
pub mod readiness;

pub type ScreenProbe = Box<dyn FnMut() -> Screen + Send>;

const LOOK: Duration = Duration::from_secs(2);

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
    armed: Option<ScreenProbe>,
    generation: u64,
    message: u64,
    queued_generation: Option<u64>,
    probe: Option<ScreenProbe>,
    spare: Option<ScreenProbe>,
    stats: Option<WatchStats>,
    actor: Option<ChannelMailboxHandle>,
    next_look: Option<tokio::time::Instant>,
    last: Option<Screen>,
    warn_long: bool,
    #[cfg(any(test, feature = "test-support"))]
    completion: Option<tokio::sync::oneshot::Sender<Observation>>,
}

impl Watch {
    fn active(&self) -> bool {
        self.stats.is_some()
    }

    fn matches_actor(&self, drive: &Drive) -> bool {
        self.actor
            .as_ref()
            .is_some_and(|actor| actor.same_actor(&drive.mailbox))
    }

    fn schedule(&mut self) {
        self.next_look = Some(tokio::time::Instant::now() + LOOK);
    }

    fn warn_if_long(&mut self, channel: u64) -> Option<tokio::time::Instant> {
        if !self.warn_long {
            return None;
        }
        let stats = self.stats.as_mut()?;
        if !stats.warned && stats.started.elapsed() >= WARN_AFTER {
            stats.warned = true;
            tracing::warn!(
                channel_id = channel,
                message_id = self.message,
                generation = self.generation,
                held_ms = stats.started.elapsed().as_millis() as u64,
                "held watch reached 120 seconds"
            );
        }
        (!stats.warned).then_some(stats.started + WARN_AFTER)
    }

    fn finish_stats(&mut self, channel: u64, reason: &'static str) {
        let _ = self.warn_if_long(channel);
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

#[cfg(any(test, feature = "test-support"))]
pub async fn advance_to_next_look(channel: u64) -> Observation {
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};

    let (sender, receiver) = tokio::sync::oneshot::channel();
    {
        let mut all = watches();
        let watch = all
            .get_mut(&channel)
            .filter(|watch| watch.active())
            .expect("the drive has a running held watch");
        assert!(watch.completion.replace(sender).is_none());
    }
    tokio::time::advance(LOOK).await;
    await_within(receiver, WAIT_CAP)
        .await
        .expect("the running watch reports its look")
}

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

pub(super) fn covers(drive: &Drive, source: Option<(u64, u64)>) -> bool {
    watches().get(&drive.channel).is_some_and(|watch| {
        watch.active()
            && watch.matches_actor(drive)
            && match source {
                None => watch.queued_generation.is_none(),
                Some((message, generation)) => {
                    watch.message == message
                        && watch
                            .queued_generation
                            .is_none_or(|queued| queued == generation)
                }
            }
    })
}

pub(super) fn next_look(drive: &Drive) -> Option<tokio::time::Instant> {
    watches()
        .get(&drive.channel)
        .filter(|watch| watch.matches_actor(drive))
        .and_then(|watch| watch.next_look)
}

pub(super) fn warning_due(drive: &Drive) -> Option<tokio::time::Instant> {
    watches()
        .get_mut(&drive.channel)
        .filter(|watch| watch.matches_actor(drive))
        .and_then(|watch| watch.warn_if_long(drive.channel))
}

pub(super) fn defer_look(drive: &Drive) {
    if let Some(watch) = watches()
        .get_mut(&drive.channel)
        .filter(|watch| watch.matches_actor(drive) && watch.next_look.is_some())
    {
        watch.schedule();
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn armed(channel: u64) -> bool {
    watches().get(&channel).is_some_and(|w| w.armed.is_some())
}

#[cfg(any(test, feature = "test-support"))]
pub fn has_watch(channel: u64) -> bool {
    watches()
        .get(&channel)
        .is_some_and(|watch| watch.armed.is_some() || watch.active())
}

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
    }) {
        return all.remove(&drive.channel);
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

pub fn watch(drive: Arc<Drive>, message: u64) {
    start(drive, message, None, false);
}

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
    if watch.matches_actor(&drive)
        && same_hold
        && watch.active()
        && watch.message == message
        && watch
            .queued_generation
            .is_none_or(|active| Some(active) == queued_generation)
    {
        watch.queued_generation = queued_generation;
        watch.spare = Some(probe);
        return watch.generation;
    }
    watch.actor = Some(drive.mailbox.clone());
    watch.spare = None;
    watch.finish_stats(drive.channel, "replaced");
    watch.generation = next_generation();
    watch.stats = Some(WatchStats::new());
    watch.warn_long = queued_generation.is_none();
    watch.message = message;
    watch.queued_generation = queued_generation;
    watch.probe = Some(probe);
    watch.last = None;
    watch.schedule();
    arm_deadline(drive);
    watch.generation
}

pub(super) type Look = Pin<Box<dyn Future<Output = bool> + Send>>;

pub(super) fn look(drive: Arc<Drive>, allowed: impl FnOnce() -> bool) -> Option<Look> {
    let mut all = watches();
    let watch = all.get_mut(&drive.channel).filter(|watch| {
        watch.matches_actor(&drive)
            && watch
                .next_look
                .is_some_and(|at| tokio::time::Instant::now() >= at)
    })?;
    if !allowed() {
        return None;
    }
    watch.next_look = None;
    Some(Box::pin(run_look(
        drive,
        watch.generation,
        watch.message,
        watch.probe.take()?,
        watch.last,
    )))
}

async fn run_look(
    drive: Arc<Drive>,
    generation: u64,
    message: u64,
    mut probe: ScreenProbe,
    last: Option<Screen>,
) -> bool {
    let channel = drive.channel;
    let read = tokio::task::spawn_blocking(move || {
        let started = std::time::Instant::now();
        (probe(), probe, started.elapsed())
    })
    .await;
    let (read, probe, elapsed) = read.map_or((None, None, None), |(read, probe, elapsed)| {
        (Some(read), Some(probe), Some(elapsed))
    });
    let unproven =
        matches!(read, Some(Screen::Unknown | Screen::Gone)) && last == Some(Screen::Unknown);
    let observed = observe_front(&drive, generation, message, read, unproven).await;
    let verdict = verdict(read, observed);
    let drive_owned = {
        let mut all = watches();
        let Some(watch) = all
            .get_mut(&channel)
            .filter(|watch| watch.matches_actor(&drive) && watch.generation == generation)
        else {
            return false;
        };
        watch.last = read;
        if let (Some(stats), Some(elapsed)) = (&mut watch.stats, elapsed) {
            stats.probe_count += 1;
            stats.probe_elapsed += elapsed;
        }
        #[cfg(any(test, feature = "test-support"))]
        watch.complete(message, read, verdict);
        match verdict {
            Verdict::Keep => {
                watch.probe = probe;
                watch.schedule();
                return false;
            }
            Verdict::End if watch.spare.is_some() => {
                watch.finish_stats(channel, "end");
                watch.generation = next_generation();
                watch.stats = Some(WatchStats::new());
                watch.probe = watch.spare.take();
                watch.last = None;
                watch.schedule();
                return false;
            }
            Verdict::End | Verdict::Wake => {
                let drive_owned = watch.queued_generation.is_some();
                watch.spare = None;
                watch.finish_stats(
                    channel,
                    if verdict == Verdict::Wake {
                        "wake"
                    } else {
                        "end"
                    },
                );
                if watch.armed.is_none() {
                    all.remove(&channel);
                }
                if verdict == Verdict::End {
                    return false;
                }
                drive_owned
            }
        }
    };
    !drive_owned
        || drive
            .mailbox
            .v2_request(|slot| {
                Ok(slot
                    .as_ref()
                    .and_then(|owner| owner.drive_state(false))
                    .is_some())
            })
            .await
            .unwrap_or(false)
}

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
            return Ok((false, false));
        };
        let Some(front) = owner.front().filter(|front| front.1.message_id == message) else {
            return Ok((false, false));
        };
        if !watches().get(&channel).is_some_and(|watch| {
            watch.generation == generation
                && watch
                    .queued_generation
                    .is_none_or(|queued| queued == front.1.queued_generation)
        }) {
            return Ok((false, false));
        }
        if crate::services::claude_tui::owner_input::pre_key_hold_enabled(channel) {
            match read {
                Some(Screen::ActiveTurn) => owner.end_episode_for_turn(&front)?,
                Some(Screen::Unknown | Screen::Gone)
                    if unproven
                        && (owner.front_hold().is_none() || owner.front_awaits_boot_read()) =>
                {
                    owner.keep_episode(&front, wall_ms(channel))?;
                    return Ok((true, true));
                }
                _ => {}
            }
        }
        Ok((true, false))
    });
    let (leads, arm) = observed.await?;
    if arm {
        arm_deadline(Arc::clone(drive));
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
