use super::*;
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep_until};

pub(super) struct BootPriority {
    provider: ShadowProvider,
    stopping: watch::Receiver<bool>,
    last_input: Option<u64>,
    wake: Arc<Notify>,
}

tokio::task_local! {
    static BOOT_PRIORITY: Arc<Notify>;
}

#[derive(Default)]
pub(in crate::services::tui_o::writer) struct BootRetry(Option<Instant>);

impl BootRetry {
    pub(in crate::services::tui_o::writer) fn reset(&mut self) {
        self.0 = None;
    }

    pub(in crate::services::tui_o::writer) async fn wait(&mut self, delay: Duration) {
        let at = *self.0.get_or_insert_with(|| Instant::now() + delay);
        tokio::select! {
            biased;
            () = sleep_until(at) => self.reset(),
            () = async {
                if let Ok(wake) = BOOT_PRIORITY.try_with(Arc::clone) {
                    wake.notified().await;
                } else {
                    std::future::pending().await
                }
            } => {}
        }
    }
}

impl ReadinessClaim {
    pub(super) fn stop_prioritizing(&self) {
        if let Some(slot) = locked(&self.readiness.hosted)
            .get_mut(&self.channel)
            .filter(|slot| slot.generation == self.generation)
        {
            slot.boot = None;
        }
    }

    pub(super) fn clear(&self, release: bool) {
        let readiness = &self.readiness;
        let mut hosted = locked(&readiness.hosted);
        let Some(slot) = hosted
            .get_mut(&self.channel)
            .filter(|slot| slot.generation == self.generation)
        else {
            return;
        };
        locked(&readiness.ready).remove(&self.channel);
        locked(&readiness.live).remove(&self.channel);
        if release {
            hosted.remove(&self.channel);
        } else {
            slot.boot = None;
            if !self.settled.load(Ordering::SeqCst) {
                self.record_startup_failure("writer actor ended abnormally", None);
            }
        }
    }

    fn prioritize_boot(
        &self,
        provider: ShadowProvider,
        stopping: watch::Receiver<bool>,
    ) -> Arc<Notify> {
        let wake = Arc::new(Notify::new());
        if let Some(slot) = locked(&self.readiness.hosted)
            .get_mut(&self.channel)
            .filter(|slot| slot.generation == self.generation)
        {
            slot.boot = Some(BootPriority {
                provider,
                stopping,
                last_input: None,
                wake: Arc::clone(&wake),
            });
        }
        wake
    }
}

pub fn prioritize_waiting_input(provider: &str, host: (u64, u64), input: u64) {
    prioritize(&PROCESS, provider, host, input);
}

fn prioritize(
    readiness: &Readiness,
    provider: &str,
    (channel, generation): (u64, u64),
    input: u64,
) {
    let mut slots = locked(&readiness.hosted);
    let Some(boot) = slots
        .get_mut(&channel)
        .filter(|slot| slot.generation == generation)
        .and_then(|slot| slot.boot.as_mut())
    else {
        return;
    };
    let provider_matches = matches!(
        (provider, boot.provider),
        ("claude", ShadowProvider::Claude) | ("codex", ShadowProvider::Codex)
    );
    if provider_matches && !*boot.stopping.borrow() && boot.last_input != Some(input) {
        boot.last_input = Some(input);
        boot.wake.notify_one();
    }
}

pub fn start_managed<I: HostIo>(
    provider: ShadowProvider,
    pg_gateway: bool,
    owned: OwnedChannels,
    prepare: impl FnOnce() -> HostParts<I>,
) -> Vec<ManagedWriterHandle> {
    let kind = match provider {
        ShadowProvider::Claude => RuntimeHandoffKind::ClaudeTui,
        ShadowProvider::Codex => RuntimeHandoffKind::CodexTui,
    };
    let ours = |(channel, channel_kind, candidate): (u64, _, Option<Candidate>)| {
        Some((channel, candidate.filter(|_| channel_kind == Some(kind))?))
    };
    let channels: Vec<_> = owned.into_iter().filter_map(ours).collect();
    if channels.is_empty() {
        return Vec::new();
    }
    let HostParts {
        io,
        runtime_root,
        gate,
        readiness,
    } = prepare();
    let mut tasks = Vec::new();
    for (channel, candidate) in channels {
        let Some(claim) = readiness.claim(channel) else {
            continue;
        };
        let execution = io.execution_permit(channel);
        if let Some(Ok(permit)) = &execution
            && let Some(run) = permit.project_run
            && readiness.project_start_failure(channel, run).is_some()
        {
            claim.release();
            continue;
        }
        let keep = Arc::new(AtomicBool::new(false));
        let reservation = candidate.late_cleanup_guard(channel, runtime_root.clone());
        let reservation = reservation.map(|guard| guard.kept_by(Arc::clone(&keep)));
        let authorized = match &execution {
            Some(Ok(_)) => true,
            Some(Err(_)) => false,
            None => {
                pg_gateway
                    && cutover::with_boot_channels(|boot| {
                        boot.and_then(|snapshot| snapshot.execution(channel))
                            .is_none()
                    })
            }
        };
        let root = match (authorized, &runtime_root) {
            (false, _) => Err("no PG gateway lease"),
            (true, None) => Err("runtime root unresolved"),
            (true, Some(root)) => Ok(root.clone()),
        };
        let root = match root {
            Ok(root) => root,
            Err(detail) => {
                hold(&io.alarms(), channel, detail);
                drop(reservation);
                claim.release();
                continue;
            }
        };
        let gate = match execution {
            Some(Ok(permit)) => permit.gate(),
            _ => Arc::clone(&gate),
        };
        let generation = claim.generation;
        let settled = Arc::clone(&claim.settled);
        let (stop, stopping) = locked(&readiness.hosted)[&channel].stop.clone();
        let retired_stop = stop.clone();
        let intake = Arc::clone(&io);
        let io = Arc::clone(&io);
        let wake = claim.prioritize_boot(provider, stopping.clone());
        let host = tokio::spawn(BOOT_PRIORITY.scope(wake, async move {
            let retirement = Arc::clone(&gate);
            {
                let mut run = Box::pin(host_channel(
                    io,
                    channel,
                    candidate,
                    provider,
                    root,
                    gate,
                    (&claim, stopping),
                ));
                tokio::select! {
                    () = &mut run => {},
                    () = retirement.execution_retired() => {
                        retired_stop.send_replace(true);
                        run.await;
                    }
                }
            }
            drop(reservation);
            if claim.settled.load(Ordering::SeqCst) {
                claim.release();
            }
        }));
        tasks.push(ManagedWriterHandle {
            channel,
            generation,
            intake_busy: Box::new(move || {
                let io = Arc::clone(&intake);
                Box::pin(async move { io.intake_busy(channel).await })
            }),
            settled,
            stop: StopOnDrop {
                signal: stop,
                armed: true,
            },
            host,
            #[cfg(any(test, feature = "test-support"))]
            keep,
        });
    }
    tasks
}

#[cfg(any(test, feature = "test-support"))]
pub(super) type PublicationPause = (oneshot::Sender<()>, oneshot::Receiver<()>);

#[cfg(any(test, feature = "test-support"))]
impl Readiness {
    pub fn pause_publication_for_test(
        &self,
        channel: u64,
    ) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (enter, entered) = oneshot::channel();
        let (release, released) = oneshot::channel();
        assert!(
            locked(&self.publication_pauses)
                .insert(channel, (enter, released))
                .is_none()
        );
        (entered, release)
    }

    pub(super) async fn await_publication_for_test(&self, channel: u64) {
        let pause = locked(&self.publication_pauses).remove(&channel);
        if let Some((entered, release)) = pause {
            let _ = entered.send(());
            let _ = release.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn waiting_input_wakes_only_its_starting_writer_without_moving_the_fallback() {
        let readiness = Arc::new(Readiness::default());
        let claim = readiness.claim(31).unwrap();
        let unrelated = readiness.claim(32).unwrap();
        let (stop, stopping) = watch::channel(false);
        let pulse = claim.prioritize_boot(ShadowProvider::Claude, stopping.clone());
        let other_pulse = unrelated.prioritize_boot(ShadowProvider::Claude, stopping);
        let target = (31, claim.generation);
        let fallback = Duration::from_secs(5);
        let started = Instant::now();
        let mut retry = BootRetry::default();
        let mut waiting = Box::pin(BOOT_PRIORITY.scope(Arc::clone(&pulse), retry.wait(fallback)));

        assert!(futures::poll!(waiting.as_mut()).is_pending());
        prioritize(&readiness, "codex", target, 301);
        prioritize(&readiness, "claude", (target.0, unrelated.generation), 301);
        prioritize(&readiness, "claude", (32, unrelated.generation), 302);
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        assert!(futures::poll!(Box::pin(other_pulse.notified())).is_ready());

        tokio::time::advance(Duration::from_secs(2)).await;
        prioritize(&readiness, "claude", target, 301);
        assert!(futures::poll!(waiting.as_mut()).is_ready());
        drop(waiting);
        assert_eq!(retry.0, Some(started + fallback));

        let mut waiting = Box::pin(BOOT_PRIORITY.scope(Arc::clone(&pulse), retry.wait(fallback)));
        prioritize(&readiness, "claude", target, 301);
        stop.send_replace(true);
        prioritize(&readiness, "claude", target, 303);
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        waiting.await;
        assert!(started.elapsed() < Duration::from_secs(6));

        claim.release();
        let replacement = readiness.claim(target.0).unwrap();
        let (replacement_stop, stopping) = watch::channel(false);
        let replacement_pulse = replacement.prioritize_boot(ShadowProvider::Claude, stopping);
        prioritize(&readiness, "claude", target, 304);
        assert!(futures::poll!(Box::pin(replacement_pulse.notified())).is_pending());
        prioritize(
            &readiness,
            "claude",
            (target.0, replacement.generation),
            304,
        );
        assert!(futures::poll!(Box::pin(replacement_pulse.notified())).is_ready());
        replacement_stop.send_replace(true);
    }
}
