//! Cheap idle observation and lossless wakeups for a publishing actor.

use std::collections::BTreeMap;

use super::native_input::NativePort;
use super::*;
use crate::services::tui_o::{
    ownership::GatewayObservation,
    shadow::{SourceId, capture::Fingerprint},
    store::{ChannelStore, wake::Listener},
};

#[derive(PartialEq)]
struct Stamp {
    transcripts: u64,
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

#[derive(Default)]
struct Transcripts {
    spool: Option<u64>,
    paths: Vec<(std::path::PathBuf, Option<Fingerprint>)>,
    revision: u64,
}

impl Transcripts {
    fn observe(&mut self, store: &ChannelStore) -> Option<u64> {
        let generation = store.spool_generation();
        if self.spool != Some(generation) {
            self.paths = store
                .cursors()
                .map(|cursor| {
                    let path = &cursor.source.path;
                    Some((path.clone(), path_stamp(path)?))
                })
                .collect::<Option<_>>()?;
            self.spool = Some(generation);
            self.revision = self.revision.wrapping_add(1);
        } else {
            for (path, before) in &mut self.paths {
                let seen = path_stamp(path)?;
                if seen != *before {
                    *before = seen;
                    self.revision = self.revision.wrapping_add(1);
                }
            }
        }
        Some(self.revision)
    }
}

impl Stamp {
    fn read(
        store: &ChannelStore,
        provider: ShadowProvider,
        paths: &mut Transcripts,
    ) -> Option<Self> {
        if store.io_failure().is_some() {
            return None;
        }
        let transcripts = paths.observe(store)?;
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
    port: Option<u64>,
}

#[cfg(unix)]
#[derive(Default)]
struct NativeTick {
    stamp: Option<NativeStamp>,
    checked_at: Option<tokio::time::Instant>,
    signal: u64,
}

pub(super) struct Tick {
    transcripts: Transcripts,
    stamp: Option<Arc<Stamp>>,
    #[cfg(unix)]
    native: NativeTick,
    listener: Listener,
    binding: Option<watch::Receiver<u64>>,
    ownership: Option<watch::Receiver<GatewayObservation>>,
    observations: Observations,
}

pub(super) enum Wake {
    Stop,
    Timer,
    Signal,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Offer {
    Unchanged,
    Due,
    #[cfg(unix)]
    Deferred,
    #[cfg(unix)]
    Retry,
}

impl Offer {
    #[cfg(unix)]
    pub(super) fn permits(&self, sources_changed: bool) -> bool {
        matches!(self, Self::Due | Self::Retry) || (*self == Self::Unchanged && sources_changed)
    }
}

struct Observations {
    opened: tokio::time::Instant,
    ticks: u64,
    eligible: u64,
    skipped: u64,
    due: u64,
    retry: u64,
    stamp_changed: u64,
    stamp_unread: u64,
    in_progress_source: Option<String>,
    blocked: BTreeMap<&'static str, u64>,
}

impl Observations {
    fn new() -> Self {
        Self {
            opened: tokio::time::Instant::now(),
            ticks: 0,
            eligible: 0,
            skipped: 0,
            due: 0,
            retry: 0,
            stamp_changed: 0,
            stamp_unread: 0,
            in_progress_source: None,
            blocked: BTreeMap::new(),
        }
    }

    #[cfg(unix)]
    fn note_progress(&mut self, source: Option<&SourceId>) {
        let current = self.in_progress_source.as_deref();
        if current.is_none() || (current == Some("scan_incomplete") && source.is_some()) {
            self.in_progress_source =
                Some(source.map_or_else(|| "scan_incomplete".into(), source_key));
        }
    }

    fn add(
        &mut self,
        channel: u64,
        blocked: Option<&'static str>,
        same: Option<bool>,
        offer: Offer,
        skipped: bool,
    ) {
        self.ticks += 1;
        self.eligible += u64::from(blocked.is_none());
        self.skipped += u64::from(skipped);
        self.due += u64::from(offer == Offer::Due);
        #[cfg(unix)]
        {
            self.retry += u64::from(offer == Offer::Retry);
        }
        match (blocked, same) {
            (Some(reason), _) => *self.blocked.entry(reason).or_default() += 1,
            (None, Some(same)) => self.stamp_changed += u64::from(!same),
            (None, None) => self.stamp_unread += 1,
        }
        if self.opened.elapsed() >= Duration::from_secs(60) {
            if self.ticks != self.skipped {
                tracing::info!(
                    channel,
                    ticks = self.ticks,
                    can_skip = self.eligible,
                    stamp_skipped = self.skipped,
                    offer_due = self.due,
                    offer_retry = self.retry,
                    stamp_changed = self.stamp_changed,
                    stamp_unread = self.stamp_unread,
                    blocked = ?self.blocked,
                    in_progress_source = self.in_progress_source.as_deref(),
                    "[tui_o] writer idle observations"
                );
            }
            *self = Self::new();
        }
    }
}

type NativeWork<'a> = (&'a NativePort, (u64, bool), Option<&'a SourceId>);

impl Tick {
    pub(super) fn new<P: DiscordPort, L: DeliveryLease, A: AlarmSink, B: BindingEvents>(
        actor: &Actor<P, L, A, B>,
    ) -> Self {
        let channel = actor.writer.channel();
        Self {
            stamp: None,
            transcripts: Transcripts::default(),
            #[cfg(unix)]
            native: NativeTick::default(),
            listener: Listener::new(channel),
            binding: Some(actor.bindings.subscribe(channel)),
            ownership: Some(actor.writer.gate.subscribe()),
            observations: Observations::new(),
        }
    }

    fn native_changed(&mut self) {
        #[cfg(unix)]
        {
            self.native.signal = self.native.signal.wrapping_add(1);
        }
    }

    pub(super) fn needs_work(
        &mut self,
        store: &ChannelStore,
        provider: ShadowProvider,
        blocked: Option<&'static str>,
        native: Option<NativeWork<'_>>,
    ) -> (bool, Offer) {
        let can_skip = blocked.is_none();
        let stamp = (can_skip || native.is_some())
            .then(|| Stamp::read(store, provider, &mut self.transcripts).map(Arc::new))
            .flatten();
        let same = stamp.as_ref().map(|_| can_skip && stamp == self.stamp);
        #[cfg(unix)]
        let offer = native.map_or(Offer::Unchanged, |work| {
            let (port, (source, in_progress), unsettled) = work;
            let work = match port.inner.work_stamp() {
                std::task::Poll::Ready(work) => work,
                std::task::Poll::Pending => {
                    self.native.stamp = None;
                    return Offer::Deferred;
                }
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
            let due = observed.writer.is_none()
                || observed.port.is_none()
                || self.native.stamp.as_ref() != Some(&observed);
            if due {
                self.native.stamp = Some(observed);
                self.native.checked_at = Some(tokio::time::Instant::now());
                Offer::Due
            } else if timed {
                if in_progress {
                    self.observations.note_progress(unsettled);
                }
                self.native.checked_at = Some(tokio::time::Instant::now());
                Offer::Retry
            } else {
                Offer::Unchanged
            }
        });
        #[cfg(not(unix))]
        let offer = Offer::Unchanged;
        self.stamp = can_skip.then_some(stamp).flatten();
        let needs_work = same != Some(true) || matches!(offer, Offer::Due);
        #[cfg(unix)]
        let needs_work = needs_work || matches!(offer, Offer::Retry);
        self.observations
            .add(store.init().channel, blocked, same, offer, !needs_work);
        (needs_work, offer)
    }

    #[cfg(unix)]
    pub(super) fn retry_input(
        &self,
        offer: Offer,
        source: u64,
        store: &ChannelStore,
    ) -> Option<(u64, u64)> {
        let seen = self.native.stamp.as_ref()?;
        let binding = seen.binding?;
        (offer == Offer::Retry
            && source == seen.source
            && seen.ledger == store.ledger().next_serial()
            && seen.writer.as_ref()?.spool == store.spool_generation()
            && self
                .binding
                .as_ref()
                .is_some_and(|rx| *rx.borrow() == binding))
        .then_some((seen.port?, binding))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn logged(ticks: &[(Option<&'static str>, Option<bool>, Offer, bool)]) -> String {
        let log = tempfile::NamedTempFile::new().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(log.reopen().unwrap())
            .finish();
        let mut seen = Observations::new();
        seen.opened -= Duration::from_secs(60);
        let opened = seen.opened;
        tracing::subscriber::with_default(subscriber, || {
            for (index, &(blocked, same, offer, skipped)) in ticks.iter().enumerate() {
                seen.opened = if index + 1 == ticks.len() {
                    opened
                } else {
                    tokio::time::Instant::now()
                };
                seen.add(7, blocked, same, offer, skipped);
            }
        });
        assert_eq!(seen.ticks, 0, "a closed window starts over");
        assert!(seen.blocked.is_empty());
        std::fs::read_to_string(log.path()).unwrap()
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn idle_progress_sample_names_a_spool_source_without_disclosing_its_path() {
        use crate::services::tui_o::writer::{
            actor::native_input::{EvidencePort, Snapshot},
            input_facts::native::Observation,
            input_notices::NoticeOrigin,
            test_support::{row, switched_over},
        };
        type Reply<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;
        struct Pending(bool);
        impl EvidencePort for Pending {
            fn retry_pending(&self) -> bool {
                self.0
            }
            fn work_stamp(&self) -> std::task::Poll<Option<u64>> {
                std::task::Poll::Ready(Some(1))
            }
            fn snapshot(&self, _: NoticeOrigin) -> Reply<'_, Result<Snapshot, String>> {
                Box::pin(async { Err("no registry".into()) })
            }
            fn offer(
                &self,
                _: Observation,
                _: Observation,
                _: usize,
                _: NoticeOrigin,
            ) -> Reply<'_, Result<bool, String>> {
                Box::pin(async { Ok(false) })
            }
            fn retry(&self) -> Reply<'_, ()> {
                Box::pin(async {})
            }
        }
        let (harness, path, source) = switched_over(&row("idle", "private"));
        let store = harness.channel();
        let mut tick = Tick {
            transcripts: Default::default(),
            stamp: None,
            native: Default::default(),
            listener: Listener::new(store.init().channel),
            binding: None,
            ownership: None,
            observations: Observations::new(),
        };
        let log = tempfile::NamedTempFile::new().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(log.reopen().unwrap())
            .finish();
        let dispatch = tracing::Dispatch::new(subscriber);
        let key = source_key(&source);
        for (progress, sample, expected) in [
            (true, Some(&source), Some(key.as_str())),
            (true, None, Some("scan_incomplete")),
            (false, None, None),
        ] {
            let port = NativePort {
                inner: Arc::new(Pending(!progress)),
            };
            let work = Some((&port, (1, progress), sample));
            tick.needs_work(&store, ShadowProvider::Claude, None, work);
            tokio::time::advance(Duration::from_secs(60)).await;
            tracing::dispatcher::with_default(&dispatch, || {
                tick.needs_work(&store, ShadowProvider::Claude, None, work);
            });
            let text = std::fs::read_to_string(log.path()).unwrap();
            let line = text.lines().last().unwrap();
            assert!(
                line.contains("[tui_o] writer idle observations") && line.contains("offer_retry=1"),
                "{line}"
            );
            assert!(!line.contains(path.to_str().unwrap()));
            if let Some(expected) = expected {
                assert!(
                    line.contains(&format!("in_progress_source={expected:?}")),
                    "{line}"
                );
            } else {
                assert!(!line.contains("in_progress_source"), "{line}");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_channel_that_missed_rest_logs_its_reasons() {
        tokio::time::advance(Duration::from_secs(120)).await;
        let rested = (None, Some(true), Offer::Unchanged, true);
        assert_eq!(logged(&[rested, rested]), "");

        let log = logged(&[
            rested,
            (Some("unsealed"), None, Offer::Unchanged, false),
            (Some("unsealed"), Some(false), Offer::Due, false),
            (Some("debt"), None, Offer::Unchanged, false),
            (None, Some(false), Offer::Unchanged, false),
            (None, None, Offer::Unchanged, false),
            (None, None, Offer::Unchanged, false),
            (None, Some(true), Offer::Due, false),
        ]);
        for field in [
            "[tui_o] writer idle observations",
            "channel=7 ticks=8 can_skip=5 stamp_skipped=1",
            "offer_due=2 offer_retry=0 stamp_changed=1 stamp_unread=2",
            "blocked={\"debt\": 1, \"unsealed\": 2}",
        ] {
            assert!(log.contains(field), "{field}: {log}");
        }

        #[cfg(unix)]
        assert!(logged(&[(None, Some(true), Offer::Retry, false)]).contains("offer_retry=1"));
    }
}
