use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};
use uuid::Uuid;

use super::live::{CardChanges, LatePort, LiveReplay};
use super::recovery::{finish_live_recorded, resumed_cards, unfinished};
use super::replay::{Error, Progress, Projection, TurnLease};
use crate::services::agy_acp::relay::output::{RecordedPrompt, Segments};
use crate::services::agy_acp::relay::{Controller, Header};
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::store::StoreError;
use crate::services::tui_o::store::agy_delivery::{TurnKey, holds_recorded, survey};
use crate::services::tui_o::writer::DeliveryLease;

const POLL: Duration = Duration::from_millis(500);
const REPOST: Duration = Duration::from_secs(5);
const STOP_LIMIT: Duration = Duration::from_secs(15);

pub type Relay = (PathBuf, Header);
type StopRequest = oneshot::Sender<bool>;
type Shown = Option<(TurnKey, CardChanges)>;

#[derive(Clone, Copy)]
struct Activity {
    running: bool,
    posting: bool,
}

#[cfg(unix)]
pub(in crate::services::discord) mod screens;

type ScreenSignal = ((Uuid, u64), watch::Sender<bool>);

struct Watch {
    typed: Option<ScreenSignal>,
    execution: Uuid,
    stops: mpsc::UnboundedSender<StopRequest>,
    activity: watch::Receiver<Activity>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some((_, tx)) = &self.typed {
            tx.send_replace(false);
        }
    }
}

pub(crate) fn signal_screen(channel: u64, keep: bool) {
    let mut all = watches();
    if let Some((_, tx)) = all.get(&channel).and_then(|w| w.typed.as_ref()) {
        if keep {
            tx.send_if_modified(|open| *open);
        } else {
            all.remove(&channel);
        }
    }
}

static WATCHES: LazyLock<Mutex<HashMap<u64, Watch>>> = LazyLock::new(Default::default);

fn watches() -> MutexGuard<'static, HashMap<u64, Watch>> {
    WATCHES.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn watched(channel: u64, execution: Uuid) -> bool {
    watches()
        .get(&channel)
        .is_some_and(|watch| watch.execution == execution)
}

pub(super) fn owns(key: TurnKey) -> bool {
    watches()
        .get(&key.destination.get())
        .is_some_and(|watch| key.is_autonomous(watch.execution))
}

pub async fn flush(channel: u64, limit: Duration) {
    let activity = watches().get(&channel).map(|watch| watch.activity.clone());
    if let Some(mut activity) = activity {
        let _ = tokio::time::timeout(limit, activity.wait_for(|now| !now.posting)).await;
    }
}

pub async fn stop(channel: u64) -> Option<bool> {
    let (reply, stopped) = oneshot::channel();
    watches()
        .get(&channel)
        .filter(|watch| watch.activity.borrow().running)?
        .stops
        .send(reply)
        .ok()?;
    let stopped = tokio::time::timeout(STOP_LIMIT, stopped).await;
    Some(matches!(stopped, Ok(Ok(true))))
}

pub async fn stop_unwatched(relay: &Relay, gate: &OwnershipGate) -> Result<Option<bool>, String> {
    let epoch = gate
        .current()
        .epoch()
        .ok_or("agy stop authority is missing")?;
    let segments = read(open(relay).await?, false).await?;
    if segments.current.is_none() {
        return Ok(None);
    }
    let stopped = halt(&mut None, relay, &segments.foreground, (gate, epoch)).await;
    Ok(Some(stopped))
}

pub fn watch<P, D, J>(
    root: PathBuf,
    relay: Relay,
    gate: Arc<OwnershipGate>,
    (port, delivery, projection): (P, D, J),
) where
    P: LatePort,
    D: DeliveryLease + 'static,
    J: Projection + Send + Sync + 'static,
{
    let Some(epoch) = gate.current().epoch() else {
        return;
    };
    let (channel, execution) = (relay.1.destination, relay.1.execution_nonce);
    let Some((seat, requests, activity)) = seat(channel, execution, None) else {
        return;
    };
    let watcher = Watcher {
        seat,
        root,
        gate,
        epoch,
        port,
        delivery,
        projection,
    };
    tokio::spawn(async move {
        if let Err(error) = watcher.run(relay, requests, activity).await {
            tracing::warn!(channel, %error, "autonomous turn watch stopped");
        }
    });
}

type Registration = (
    Seat,
    mpsc::UnboundedReceiver<StopRequest>,
    watch::Sender<Activity>,
);
fn seat(channel: u64, execution: Uuid, typed: Option<ScreenSignal>) -> Option<Registration> {
    let (stops, requests) = mpsc::unbounded_channel();
    let (activity, progress) = watch::channel(Activity {
        running: false,
        posting: typed.is_none(),
    });
    {
        let mut watches = watches();
        if watches.get(&channel).is_some_and(|watch| {
            watch.execution == execution
                && watch.typed.as_ref().map(|t| t.0) == typed.as_ref().map(|t| t.0)
        }) {
            return None;
        }
        let watch = Watch {
            execution,
            typed,
            stops: stops.clone(),
            activity: progress,
        };
        watches.insert(channel, watch);
    }
    Some((Seat { channel, stops }, requests, activity))
}

struct Seat {
    channel: u64,
    stops: mpsc::UnboundedSender<StopRequest>,
}

impl Seat {
    fn release(&self, watches: &mut HashMap<u64, Watch>) {
        if watches
            .get(&self.channel)
            .is_some_and(|watch| watch.stops.same_channel(&self.stops))
        {
            watches.remove(&self.channel);
        }
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        self.release(&mut watches());
    }
}

struct Watcher<P, D, J> {
    seat: Seat,
    root: PathBuf,
    gate: Arc<OwnershipGate>,
    epoch: u64,
    port: P,
    delivery: D,
    projection: J,
}

impl<P: LatePort, D: DeliveryLease, J: Projection> Watcher<P, D, J> {
    async fn run(
        &self,
        relay: Relay,
        mut stops: mpsc::UnboundedReceiver<StopRequest>,
        activity: watch::Sender<Activity>,
    ) -> Result<(), String> {
        let (dir, header) = &relay;
        let authority = (self.gate.as_ref(), self.epoch);
        let mut owner = self.gate.subscribe();
        let settled: HashSet<_> = survey(&self.root, self.seat.channel)
            .map_err(|error| format!("{error:?}"))?
            .iter()
            .filter(|state| state.is_terminal())
            .map(|state| state.lease().key)
            .collect();
        let mut segments = open(&relay).await?;
        let (mut held, mut shown, mut started, mut gone) = (None, None, None, false);
        loop {
            if owner.borrow_and_update().epoch() != Some(self.epoch) {
                return Ok(());
            }
            segments = read(segments, gone).await?;
            if !segments.unanswered.is_empty()
                && let Some(controller) = held.take()
            {
                match Controller::answer(controller, (dir, header), &mut segments, authority).await
                {
                    Ok(controller) => held = Some(controller),
                    Err(error) => {
                        tracing::warn!(channel = self.seat.channel, %error, "autonomous turn reply held");
                        tokio::time::sleep(POLL).await;
                    }
                }
            }
            let (running, foreground) = (segments.current.is_some(), segments.foreground.clone());
            activity.send_replace(Activity {
                running,
                posting: true,
            });
            let posted = {
                let mut posting = std::pin::pin!(self.publish(&settled, &mut segments, &mut shown));
                loop {
                    tokio::select! {
                        biased;
                        Some(reply) = stops.recv() => {
                            let _ = reply.send(halt(&mut held, &relay, &foreground, authority).await);
                        }
                        posted = &mut posting => break posted.map_err(|error| format!("{error:?}"))?,
                    }
                }
            };
            activity.send_replace(Activity {
                running,
                posting: !posted,
            });
            if posted {
                let replaced = started
                    .replace(foreground.clone())
                    .is_some_and(|started| started != foreground);
                let prompting = replaced || !segments.requests.is_empty();
                if segments.ended || (prompting && self.leave()) {
                    return Ok(());
                }
            }
            if held.is_none() && !gone {
                match Controller::watch(dir, header).await {
                    Ok(controller) => held = controller,
                    Err(error)
                        if matches!(
                            error.kind(),
                            ErrorKind::NotFound | ErrorKind::ConnectionRefused
                        ) =>
                    {
                        gone = true;
                        continue;
                    }
                    Err(error) => {
                        tracing::debug!(channel = self.seat.channel, %error, "relay seat held");
                    }
                }
                if held.is_some() && !segments.unanswered.is_empty() {
                    continue;
                }
            }
            tokio::select! {
                biased;
                _ = owner.changed() => {}
                Some(reply) = stops.recv() => {
                    let _ = reply.send(halt(&mut held, &relay, &foreground, authority).await);
                }
                () = tokio::time::sleep(REPOST), if !posted => held = None,
                () = tokio::time::sleep(POLL), if held.is_some() && !segments.unanswered.is_empty() => {}
                grown = growth(&mut held, segments.position()), if segments.unanswered.is_empty() || held.is_none() => {
                    if !grown {
                        held = None;
                    }
                }
            }
        }
    }

    fn leave(&self) -> bool {
        let mut watches = watches();
        let settled = unfinished(&self.root, self.seat.channel).is_ok_and(|turns| turns.is_empty());
        if !settled {
            self.seat.release(&mut watches);
        }
        !settled
    }

    async fn publish(
        &self,
        settled: &HashSet<TurnKey>,
        segments: &mut Segments,
        shown: &mut Shown,
    ) -> Result<bool, Error> {
        while let Some(segment) = segments.closed.front() {
            if !settled.contains(&segment.ownership().0) && !self.post(segment, shown).await? {
                return Ok(false);
            }
            segments.closed.pop_front();
        }
        match &segments.current {
            Some(segment) => self.post(segment, shown).await,
            None => Ok(true),
        }
    }

    async fn post(&self, segment: &RecordedPrompt, shown: &mut Shown) -> Result<bool, Error> {
        let posted = self.show(segment, shown).await;
        if !matches!(posted, Ok(true)) {
            *shown = None;
        }
        match posted {
            Err(Error::Store(StoreError::Io(error))) if error.kind() == ErrorKind::WouldBlock => {
                Ok(false)
            }
            posted => posted,
        }
    }

    async fn show(&self, segment: &RecordedPrompt, shown: &mut Shown) -> Result<bool, Error> {
        let (key, execution) = segment.ownership();
        let ended = segment.terminal.is_some();
        let cards = |changes: &mut CardChanges| {
            resumed_cards(&self.root, self.seat.channel, segment, changes).0
        };
        let mut fresh = None;
        if let Some((_, changes)) = shown.as_mut().filter(|(shown, _)| *shown == key) {
            let cards = cards(changes);
            if cards.is_empty() && !ended {
                return Ok(true);
            }
            fresh = Some(cards);
        }
        let (gate, epoch) = (self.gate.as_ref(), self.epoch);
        let lease = TurnLease {
            key,
            revision: NonZeroU64::MIN,
        };
        let mut live = if holds_recorded(&self.root, key, execution)? {
            LiveReplay::open_recorded(&self.root, gate, epoch, lease, execution, None)?
        } else {
            let source = (execution, &[][..], None);
            LiveReplay::reserve_recorded(&self.root, gate, epoch, lease, source, None)?
        };
        if !live.sealed() {
            let fresh = fresh.unwrap_or_else(|| {
                let mut changes = live.changes();
                let cards = cards(&mut changes);
                *shown = Some((key, changes));
                cards
            });
            live.record(fresh)?;
        }
        if live.drain_all(&self.port, &self.delivery).await? != Progress::Complete {
            return Ok(false);
        }
        if !ended {
            return Ok(true);
        }
        let plan = live.seal(segment, None, Default::default(), None)?;
        let (port, delivery) = (&self.port, &self.delivery);
        let settle = finish_live_recorded(live, &plan, port, delivery, &self.projection);
        Ok(settle.await?)
    }
}

async fn open((dir, header): &Relay) -> Result<Segments, String> {
    let (dir, header) = (dir.clone(), header.clone());
    tokio::task::spawn_blocking(move || Segments::open(&dir, &header))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

async fn read(mut segments: Segments, gone: bool) -> Result<Segments, String> {
    tokio::task::spawn_blocking(move || segments.advance(gone).map(|()| segments))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

async fn growth(held: &mut Option<Controller>, position: u64) -> bool {
    match held {
        Some(controller) => controller.after(position).await.is_ok(),
        None => {
            tokio::time::sleep(POLL).await;
            true
        }
    }
}

async fn halt(
    held: &mut Option<Controller>,
    (dir, header): &Relay,
    foreground: &Option<(String, u64)>,
    authority: (&OwnershipGate, u64),
) -> bool {
    let Some(last) = foreground else {
        return false;
    };
    let mut refused = false;
    for _ in 0..40 {
        let controller = match held.take() {
            Some(controller) => Some(controller),
            None => Controller::watch(dir, header).await.ok().flatten(),
        };
        let Some(controller) = controller else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let stopped = controller.stop_autonomous((dir, header), last.clone(), authority);
        if stopped.await == Ok(true) {
            return true;
        }
        if std::mem::replace(&mut refused, true) {
            break;
        }
    }
    false
}
