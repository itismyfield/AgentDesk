//! Cheap idle observation and lossless wakeups for a publishing actor.

use super::*;
use crate::services::tui_o::{
    ownership::GatewayOwnership,
    shadow::capture::Fingerprint,
    store::{ChannelStore, wake::Listener},
};
use std::path::{Path, PathBuf};

const CARD_APPEND_POLL: Duration = Duration::from_millis(250);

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

pub(super) struct Tick {
    stamp: Option<Stamp>,
    card_append: Option<(PathBuf, Fingerprint, u64)>,
    listener: Listener,
    binding: Option<watch::Receiver<u64>>,
    ownership: Option<watch::Receiver<GatewayOwnership>>,
    observations: Observations,
}

pub(super) enum Wake {
    Stop,
    Timer,
    Signal,
    TranscriptAppend,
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
            card_append: None,
            listener: Listener::new(channel),
            binding: Some(actor.bindings.subscribe(channel)),
            ownership: Some(actor.writer.gate.subscribe()),
            observations: Observations::new(),
        }
    }

    pub(super) fn needs_work(
        &mut self,
        store: &ChannelStore,
        provider: ShadowProvider,
        can_skip: bool,
    ) -> bool {
        // Sample before work so a write racing with capture still differs on the next tick.
        let stamp = can_skip.then(|| Stamp::read(store, provider)).flatten();
        let same = stamp.is_some() && stamp == self.stamp;
        self.stamp = stamp;
        self.observations.add(store.init().channel, can_skip, same);
        !same
    }

    pub(super) async fn wait<P: DiscordPort, L: DeliveryLease, A: AlarmSink, B: BindingEvents>(
        &mut self,
        actor: &mut Actor<P, L, A, B>,
        demand: &Demand,
        commands: &mut Option<codex_submission::Receiver>,
        stop: &mut watch::Receiver<bool>,
        delay: Duration,
    ) -> Wake {
        let card_source = if delay > CARD_APPEND_POLL
            && matches!(
                actor.sources.transition_provider(),
                ShadowProvider::Claude | ShadowProvider::Codex
            )
            && self
                .ownership
                .as_ref()
                .is_some_and(|owner| owner.borrow().epoch().is_some())
            && actor
                .deriver
                .cards
                .as_ref()
                .is_some_and(|cards| cards.source_wake_enabled())
        {
            actor.sources.card_append_probe()
        } else {
            None
        };
        tokio::select! {
            biased;
            result = stop.changed() => if result.is_err() || *stop.borrow() { return Wake::Stop; },
            request = command(commands) => match request {
                Some(request) => commands.as_ref().unwrap().apply(&mut actor.writer, request),
                None => *commands = None,
            },
            () = changed(&mut self.binding) => {},
            () = changed(&mut self.ownership) => {},
            () = self.listener.notified() => {},
            () = demand.0.wake.notified() => {},
            () = async {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
            } => return Wake::Timer,
            () = card_append(card_source, &mut self.card_append) => {
                return Wake::TranscriptAppend;
            },
        }
        self.stamp = None;
        Wake::Signal
    }
}

async fn card_append(source: Option<(&Path, u64)>, seen: &mut Option<(PathBuf, Fingerprint, u64)>) {
    let Some((path, read_through)) = source else {
        return std::future::pending().await;
    };
    loop {
        tokio::time::sleep(CARD_APPEND_POLL).await;
        let Some(Some(stamp)) = path_stamp(path) else {
            continue;
        };
        if stamp.len <= read_through
            || seen
                .as_ref()
                .is_some_and(|(previous, fingerprint, previous_read)| {
                    previous.as_path() == path
                        && fingerprint == &stamp
                        && *previous_read == read_through
                })
        {
            continue;
        }
        *seen = Some((path.to_path_buf(), stamp, read_through));
        return;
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
