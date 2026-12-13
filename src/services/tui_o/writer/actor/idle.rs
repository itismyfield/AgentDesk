//! Cheap idle observation and lossless wakeups for a publishing actor.

use super::*;
use crate::services::tui_o::{
    ownership::GatewayOwnership,
    shadow::capture::Fingerprint,
    store::{ChannelStore, wake::Listener},
};

#[derive(PartialEq)]
struct Stamp {
    transcripts: Vec<Option<Fingerprint>>,
    spool: u64,
    restart_notices: Option<Fingerprint>,
    codex_ends: Option<Fingerprint>,
}

fn path_stamp(path: &std::path::Path) -> Option<Option<Fingerprint>> {
    match std::fs::metadata(path) {
        Ok(meta) => Some(Some(Fingerprint::of(&meta).ok()?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(None),
        Err(_) => None,
    }
}

impl Stamp {
    fn read(store: &ChannelStore, provider: ShadowProvider) -> Option<Self> {
        if store.io_failure().is_some() {
            return None;
        }
        let transcripts = store
            .cursors()
            .map(|cursor| path_stamp(&cursor.source.path))
            .collect::<Option<_>>()?;
        let codex_ends = if provider == ShadowProvider::Codex
            && let Some(path) = store.codex_end_path()
        {
            path_stamp(&path)?
        } else {
            None
        };
        Some(Self {
            transcripts,
            spool: store.spool_generation(),
            restart_notices: store.restart_notice_stamp().ok()?,
            codex_ends,
        })
    }
}

#[cfg(unix)]
#[derive(PartialEq)]
struct NativeStamp {
    writer: Option<Arc<Stamp>>,
    source: u64,
    binding: Option<u64>,
    ledger: u64,
    signal: u64,
    port: Option<native_input::WorkStamp>,
}

#[cfg(unix)]
#[derive(Default)]
struct NativeTick {
    stamp: Option<NativeStamp>,
    checked_at: Option<tokio::time::Instant>,
    signal: u64,
}

pub(super) struct Tick {
    stamp: Option<Arc<Stamp>>,
    #[cfg(unix)]
    native: NativeTick,
    listener: Listener,
    binding: Option<watch::Receiver<u64>>,
    ownership: Option<watch::Receiver<GatewayOwnership>>,
    observations: Observations,
}

pub(super) enum Wake {
    Stop,
    Timer,
    Signal,
}

#[derive(PartialEq)]
pub(super) enum Offer {
    Unchanged,
    Due,
    #[cfg(unix)]
    Deferred,
}

impl Offer {
    #[cfg(unix)]
    pub(super) fn permits(self, sources_changed: bool) -> bool {
        self == Self::Due || (self == Self::Unchanged && sources_changed)
    }
}

struct Observations {
    opened: tokio::time::Instant,
    ticks: u64,
    eligible: u64,
    skipped: u64,
}

impl Observations {
    fn new() -> Self {
        Self {
            opened: tokio::time::Instant::now(),
            ticks: 0,
            eligible: 0,
            skipped: 0,
        }
    }

    fn add(&mut self, channel: u64, can_skip: bool, skipped: bool) {
        self.ticks += 1;
        self.eligible += u64::from(can_skip);
        self.skipped += u64::from(skipped);
        if self.opened.elapsed() >= Duration::from_secs(60) {
            tracing::info!(
                channel,
                ticks = self.ticks,
                can_skip = self.eligible,
                stamp_skipped = self.skipped,
                "[tui_o] writer idle observations"
            );
            *self = Self::new();
        }
    }
}

impl Tick {
    pub(super) fn new<P: DiscordPort, L: DeliveryLease, A: AlarmSink, B: BindingEvents>(
        actor: &Actor<P, L, A, B>,
    ) -> Self {
        let channel = actor.writer.channel();
        Self {
            stamp: None,
            #[cfg(unix)]
            native: NativeTick::default(),
            listener: Listener::new(channel),
            binding: Some(actor.bindings.subscribe(channel)),
            ownership: Some(actor.writer.gate.subscribe()),
            observations: Observations::new(),
        }
    }

    pub(super) fn native_changed(&mut self) {
        #[cfg(unix)]
        {
            self.native.signal = self.native.signal.wrapping_add(1);
        }
    }

    pub(super) fn needs_work(
        &mut self,
        store: &ChannelStore,
        provider: ShadowProvider,
        can_skip: bool,
        native: Option<(&native_input::NativePort, (u64, bool))>,
    ) -> (bool, Offer) {
        let stamp = (can_skip || native.is_some())
            .then(|| Stamp::read(store, provider).map(Arc::new))
            .flatten();
        let same = can_skip && stamp.is_some() && stamp == self.stamp;
        #[cfg(unix)]
        let offer = native.map_or(Offer::Unchanged, |(port, (source, in_progress))| {
            let work = match port.inner.work_stamp() {
                native_input::WorkSample::Ready(work) => Some(work),
                native_input::WorkSample::Deferred => return Offer::Deferred,
                native_input::WorkSample::Untracked => None,
            };
            let observed = NativeStamp {
                writer: stamp.clone(),
                source,
                binding: self.binding.as_ref().map(|rx| *rx.borrow()),
                ledger: store.ledger().next_serial(),
                signal: self.native.signal,
                port: work,
            };
            let timed = self
                .native
                .checked_at
                .is_none_or(|at| at.elapsed() >= POLL_INTERVAL)
                && (in_progress || port.inner.retry_pending());
            let due = timed
                || observed.writer.is_none()
                || observed.port.is_none()
                || self.native.stamp.as_ref() != Some(&observed);
            if due {
                self.native.stamp = Some(observed);
                self.native.checked_at = Some(tokio::time::Instant::now());
                Offer::Due
            } else {
                Offer::Unchanged
            }
        });
        #[cfg(not(unix))]
        let offer = Offer::Unchanged;
        self.stamp = can_skip.then_some(stamp).flatten();
        let needs_work = !same || offer == Offer::Due;
        self.observations
            .add(store.init().channel, can_skip, !needs_work);
        (needs_work, offer)
    }

    #[cfg(unix)]
    pub(super) fn native_observed(&mut self, source: u64) {
        if let Some(stamp) = &mut self.native.stamp {
            stamp.source = source;
        }
        self.native.checked_at = Some(tokio::time::Instant::now());
    }

    pub(super) async fn wait<P: DiscordPort, L: DeliveryLease, A: AlarmSink, B: BindingEvents>(
        &mut self,
        actor: &mut Actor<P, L, A, B>,
        demand: &Demand,
        commands: &mut Option<codex_submission::Receiver>,
        stop: &mut watch::Receiver<bool>,
        delay: Duration,
    ) -> Wake {
        let native_signal = tokio::select! {
            biased;
            result = stop.changed() => {
                if result.is_err() || *stop.borrow() { return Wake::Stop; }
                false
            },
            request = command(commands) => {
                match request {
                    Some(request) => commands.as_ref().unwrap().apply(&mut actor.writer, request),
                    None => *commands = None,
                }
                false
            },
            () = changed(&mut self.binding) => true,
            () = changed(&mut self.ownership) => true,
            () = self.listener.notified() => true,
            () = demand.0.wake.notified() => false,
            () = async {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
            } => return Wake::Timer,
        };
        if native_signal {
            self.native_changed();
        }
        self.stamp = None;
        Wake::Signal
    }
}

async fn changed<T>(receiver: &mut Option<watch::Receiver<T>>) {
    if let Some(watch) = receiver
        && watch.changed().await.is_ok()
    {
        return;
    }
    *receiver = None;
    std::future::pending().await
}

async fn command(
    receiver: &mut Option<codex_submission::Receiver>,
) -> Option<codex_submission::Request> {
    match receiver {
        Some(receiver) => receiver.next().await,
        None => std::future::pending().await,
    }
}
