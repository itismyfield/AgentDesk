//! One actor per adopted channel, creating its first store unless Legacy took it.
//! Ready while resumed and owned by the gateway lease.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use super::activation::ActivationFacts;
use super::actor::{self, Demand, Owing, Undelivered};
use super::binding::BindingEvents;
use super::deliver::{ChannelWriter, StopCause};

use super::{AlarmSink, DeliveryLease, DiscordPort, ReaderConfig, WriterAlarm, WriterConfig};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::tui_o::channel_policy::{Adoption, Candidate, Site};
use crate::services::tui_o::cutover;
use crate::services::tui_o::ownership::{GatewayObservation, OwnershipGate};
use crate::services::tui_o::shadow::ShadowProvider;
use crate::services::tui_o::store::ChannelStore;

mod activation_io;
pub mod agy_host;
mod child_retirement;
pub(super) mod first_init;
mod fresh_input;
mod managed_start;
mod missing;
#[cfg(unix)]
pub use missing::MissingEligibility;
mod recover;
mod restart;
type ClearReply = oneshot::Sender<Result<(), String>>;
mod transition;
pub use super::actor::native_input::RepostTurn;
use super::actor::native_input::{hold, stopped, unless_stopped};
pub use activation_io::{Custody, FencedFacts};
pub use child_retirement::{ChildStores, keep_stoppable};
pub use fresh_input::initial_fresh_refusal;
pub(super) use managed_start::BootRetry;
use recover::Recovered;
/// Only pane writers enter the native turn retirement callback.
pub enum PaneAdoptionProvider {
    Claude,
    Codex,
}

/// What the gateway runtime supplies; asked only for channels O owns.
pub trait HostIo: Send + Sync + 'static {
    type Port: DiscordPort;
    type Lease: DeliveryLease + 'static;
    type Alarms: AlarmSink + Clone + 'static;
    type Bindings: BindingEvents;
    fn presence_due(&self) -> impl FnMut() -> bool + Send + 'static {
        || true
    }
    /// Resolves once the gateway's HTTP client and the bot's own id are known.
    fn port(&self) -> impl Future<Output = Arc<Self::Port>> + Send;
    fn port_for(
        &self,
        _channel: u64,
    ) -> impl Future<Output = Result<Arc<Self::Port>, String>> + Send {
        Box::pin(async move { Ok(self.port().await) })
    }
    fn execution_permit(
        &self,
        _channel: u64,
    ) -> Option<Result<Arc<crate::services::tui_o::ownership::execution::OwnerPermit>, String>>
    {
        None
    }
    #[cfg(unix)]
    fn hosted_scope(&self) -> Option<(&sqlx::PgPool, &str, MissingEligibility)> {
        None
    }

    /// Only a current Absent publication permits parking the latest missing source.
    fn producer_observation(
        &self,
        _channel: u64,
        _provider: ShadowProvider,
    ) -> impl Future<Output = Option<super::ProducerObservation>> + Send {
        std::future::ready(Some(super::ProducerObservation::default()))
    }
    fn native_inputs(
        &self,
        _channel: u64,
        _provider: ShadowProvider,
    ) -> Option<super::actor::native_input::NativePort> {
        None
    }
    fn lease(&self) -> Self::Lease;
    /// A channel's writer stopped for good; the shared lease turns its verified episodes Unknown.
    fn writer_unavailable(&self, channel: u64) {
        self.lease().writer_unavailable(channel);
    }
    fn alarms(&self) -> Self::Alarms;
    fn bindings(&self, channel: u64, provider: ShadowProvider) -> Arc<Self::Bindings>;
    /// Enables new late-adoption attempts; a reserved channel stays Legacy while off.
    fn late_adopt_enabled(&self) -> bool {
        false
    }
    /// Asked only for a channel with no store yet, before its first `init`, while the gate is Owned.
    fn activation_facts(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> impl Future<Output = Result<ActivationFacts, String>> + Send;
    /// Fresh intake facts held through deferred activation; hosts without a fence refuse it.
    fn intake_fence(
        &self,
        _channel: u64,
        _provider: ShadowProvider,
    ) -> impl Future<Output = Result<FencedFacts, String>> + Send {
        std::future::ready(Err("this host has no intake fence".into()))
    }
    /// The fence for a prelaunch init, where an input row nobody claimed yet is held, not run.
    fn prelaunch_fence(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> impl Future<Output = Result<FencedFacts, String>> + Send {
        self.intake_fence(channel, provider)
    }
    /// Legacy custody under its adoption lock before first `init`; never judges TUI output.
    fn local_custody(&self, channel: u64, provider: ShadowProvider) -> Result<Custody, String>;
    fn intake_busy(&self, channel: u64) -> impl Future<Output = bool> + Send;
    fn relaying(&self, channel: u64) -> bool;
    /// Called once a first activation committed the channel, before it is ready for intake.
    fn adopted(&self, channel: u64, provider: ShadowProvider) {
        let pane = match provider {
            ShadowProvider::Claude => PaneAdoptionProvider::Claude,
            ShadowProvider::Codex => PaneAdoptionProvider::Codex,
            ShadowProvider::Antigravity => return,
        };
        self.pane_adopted(channel, pane);
    }
    fn pane_adopted(&self, _channel: u64, _provider: PaneAdoptionProvider) {}
    /// The writer can drain retained inputs now; called after publishing readiness.
    fn input_ready(&self, channel: u64, provider: ShadowProvider) {
        let _ = (channel, provider);
    }
    /// The channel's re-post turn for one actor start; none leaves the writer as it was.
    fn repost(&self, _channel: u64, _port: &Arc<Self::Port>) -> Option<RepostTurn<Self>> {
        None
    }
}

/// Channels reserved by a host claim, and those whose actor is ready to take work.
#[derive(Default)]
pub struct Readiness {
    hosted: Mutex<BTreeMap<u64, HostSlot>>,
    ready: Mutex<BTreeSet<u64>>,
    live: Mutex<BTreeMap<u64, Live>>,
    startup_failures: Mutex<BTreeMap<u64, String>>,
    claims: AtomicU64,
    #[cfg(any(test, feature = "test-support"))]
    publication_pauses: Mutex<BTreeMap<u64, managed_start::PublicationPause>>,
}

struct HostSlot {
    generation: u64,
    boot: Option<managed_start::BootPriority>,
}

/// Keeps a channel reserved until every child settled; an abnormal exit closes readiness.
struct ReadinessClaim {
    readiness: Arc<Readiness>,
    channel: u64,
    generation: u64,
    settled: Arc<AtomicBool>,
}

impl ReadinessClaim {
    /// Clears readiness and frees the channel only after its host and actor ended.
    fn release(self) {
        self.clear(true);
    }

    fn record_startup_failure(&self, detail: &str) {
        locked(&self.readiness.startup_failures).insert(self.channel, detail.to_owned());
        crate::services::tui_o::store::wake_writer(self.channel);
    }
}

impl Drop for ReadinessClaim {
    fn drop(&mut self) {
        self.clear(false);
    }
}

/// What a hosted channel's readiness is derived from, kept so intake can read it directly.
struct Live {
    gate: Arc<OwnershipGate>,
    resumed: watch::Receiver<bool>,
    unsettled: watch::Receiver<Option<usize>>,
    owed: OwedView,
    stopping: watch::Receiver<bool>,
    submission: Option<actor::codex_submission::Port>,
    transition: Option<super::transition_port::TransitionPort>,
    clear_blocked: Option<mpsc::Sender<ClearReply>>,
    halted_fresh: bool,
    claude_missing: Option<Arc<missing::ClaudeMissing>>,
}

impl Live {
    fn running(&self) -> bool {
        !*self.stopping.borrow() && self.resumed.has_changed().is_ok()
    }
}

/// The actor's published owed view and the demand that requests a store read.
#[derive(Clone)]
pub struct OwedView {
    pub published: watch::Receiver<Option<Undelivered>>,
    pub demand: Demand,
}

fn locked<T>(set: &Mutex<T>) -> MutexGuard<'_, T> {
    set.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WriterState {
    Absent,
    Starting,
    Ready,
    Down,
    Failed,
}

impl Readiness {
    /// The generation whose claim hosts `channel`, read now. A claim is not a live host: one whose
    /// actor ended abnormally keeps it. No claim does mean no host, as each claims before it spawns.
    pub fn hosted_by(&self, channel: u64) -> Option<u64> {
        locked(&self.hosted)
            .get(&channel)
            .map(|slot| slot.generation)
    }
    pub fn is_ready(&self, channel: u64) -> bool {
        locked(&self.ready).contains(&channel)
    }

    fn set(&self, channel: u64, ready: bool) {
        let mut set = locked(&self.ready);
        if ready {
            set.insert(channel);
        } else {
            set.remove(&channel);
        }
    }

    /// Only the first claim of a channel hosts it until released, so a channel never has two actors.
    fn claim(self: &Arc<Self>, channel: u64) -> Option<ReadinessClaim> {
        let mut hosted = locked(&self.hosted);
        if hosted.contains_key(&channel) {
            return None;
        }
        let generation = self.claims.fetch_add(1, Ordering::SeqCst) + 1;
        hosted.insert(
            channel,
            HostSlot {
                generation,
                boot: None,
            },
        );
        let readiness = Arc::clone(self);
        Some(ReadinessClaim {
            readiness,
            channel,
            generation,
            settled: Arc::new(AtomicBool::new(true)),
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn claim_for_test(self: &Arc<Self>, channel: u64) -> impl Drop + use<> {
        struct Release(Option<ReadinessClaim>);
        impl Drop for Release {
            fn drop(&mut self) {
                self.0.take().unwrap().release();
            }
        }
        Release(Some(
            self.claim(channel).expect("channel has no writer claim"),
        ))
    }

    pub fn is_hosted(&self, channel: u64) -> bool {
        locked(&self.hosted).contains_key(&channel)
    }

    /// Whether the channel's running writer obeys `gate`, so only that gate can retire it.
    pub fn hosted_under(&self, channel: u64, gate: &Arc<OwnershipGate>) -> bool {
        let live = locked(&self.live);
        live.get(&channel)
            .is_some_and(|live| Arc::ptr_eq(&live.gate, gate))
    }

    fn track(
        &self,
        channel: u64,
        gate: Arc<OwnershipGate>,
        (resumed, unsettled, owed, stopping): Watched,
    ) {
        let live = Live {
            gate,
            resumed,
            unsettled,
            owed,
            stopping,
            submission: None,
            transition: None,
            clear_blocked: None,
            halted_fresh: false,
            claude_missing: None,
        };
        locked(&self.live).insert(channel, live);
    }

    pub(crate) fn writer_state(&self, channel: u64) -> WriterState {
        let hosted = locked(&self.hosted);
        let live = locked(&self.live);
        match live.get(&channel) {
            _ if locked(&self.startup_failures).contains_key(&channel) => WriterState::Failed,
            None if hosted.contains_key(&channel) => WriterState::Starting,
            None => WriterState::Absent,
            Some(live) if *live.stopping.borrow() || live.clear_blocked.is_some() => {
                WriterState::Down
            }
            Some(live)
                if live.resumed.has_changed().is_ok()
                    && *live.resumed.borrow()
                    && owned_now(&live.gate)
                    && self.is_ready(channel) =>
            {
                WriterState::Ready
            }
            Some(_) => WriterState::Starting,
        }
    }

    pub fn accepts(&self, channel: u64) -> bool {
        self.writer_state(channel) == WriterState::Ready
    }

    /// Rotated-away sources the channel's running actor has not retired, as its last poll read
    /// them; `None` when no actor runs, its store could not be read or Herdr is not configured.
    fn rotation_unsettled(&self, channel: u64) -> Option<usize> {
        let live = locked(&self.live);
        let unsettled = &live.get(&channel)?.unsettled;
        unsettled.has_changed().ok()?;
        *unsettled.borrow()
    }

    /// Running actor's owed view, cloned under the map lock; `None` without an actor.
    pub fn undelivered(&self, channel: u64) -> Option<OwedView> {
        let live = locked(&self.live);
        Some(live.get(&channel)?.owed.clone())
    }

    /// What the running actor owes as read by a poll after this ask; `None` without an actor,
    /// on an unreadable store, or with no such poll within `limit`.
    pub async fn undelivered_after(
        &self,
        channel: u64,
        limit: std::time::Duration,
    ) -> Option<Undelivered> {
        let view = self.undelivered(channel)?;
        let mut published = view.published;
        let wanting = view.demand.want();
        // What is already there was published before this ask, including the initial `None`.
        published.borrow_and_update();
        let answer = async {
            loop {
                published.changed().await.ok()?;
                let poll = published.borrow_and_update().clone();
                if poll
                    .as_ref()
                    .is_none_or(|poll| poll.asked >= wanting.asked())
                {
                    return poll;
                }
            }
        };
        tokio::time::timeout(limit, answer).await.ok()?
    }

    pub fn submission(&self, channel: u64) -> Option<actor::codex_submission::Port> {
        locked(&self.live).get(&channel)?.submission.clone()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn drop_submission_for_tests(&self, channel: u64) {
        if let Some(live) = locked(&self.live).get_mut(&channel) {
            live.submission = None;
        }
    }

    pub(super) fn with_submission<T>(
        &self,
        channel: u64,
        consume: impl FnOnce(&actor::codex_submission::Port) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let live = locked(&self.live);
        let live = live.get(&channel).ok_or("actor_unavailable")?;
        if *live.stopping.borrow()
            || live.resumed.has_changed().is_err()
            || !self.is_ready(channel)
            || !*live.resumed.borrow()
            || !owned_now(&live.gate)
        {
            return Err("actor_unavailable");
        }
        let port = live.submission.as_ref().ok_or("actor_unavailable")?;
        if !port.sources_unsuspended() {
            return Err("suspended_sources");
        }
        consume(port)
    }

    /// Hosts `owed` for `channel` as a running actor would publish it, with no actor behind it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn track_owed_for_test(&self, channel: u64, owed: OwedView) {
        let gate = Arc::new(OwnershipGate::default());
        self.track(
            channel,
            gate,
            (
                watch::channel(false).1,
                watch::channel(None).1,
                owed,
                watch::channel(false).1,
            ),
        );
    }
}

type Published = (
    watch::Receiver<GatewayObservation>,
    watch::Receiver<bool>,
    watch::Receiver<bool>,
);

type Watched = (
    watch::Receiver<bool>,
    watch::Receiver<Option<usize>>,
    OwedView,
    watch::Receiver<bool>,
);

// Every live entry this process judges goes through this readiness, so the turn host's writer
// judgement is installed before any entry exists.
static PROCESS: LazyLock<Arc<Readiness>> = LazyLock::new(|| {
    install_fresh_start_checks();
    Arc::default()
});

pub(in crate::services::tui_o) fn install_fresh_start_checks() {
    #[cfg(unix)]
    crate::services::claude::herdr_turn::handoff::install_missing_writer_checks(
        has_claude_missing_claim,
        admits_claude_missing,
    );
    crate::services::codex::fresh_start::install(initial_fresh_refusal, |channel| {
        if cutover::intake_route::selected_codex_input("codex", channel)
            && !channel_accepts(channel)
        {
            initial_fresh_refusal(channel)
        } else {
            None
        }
    });
}

pub fn process_readiness() -> Arc<Readiness> {
    Arc::clone(&PROCESS)
}

/// Whether this process's writer can take work for `channel`; false for any channel O does not own.
pub fn channel_accepts(channel: u64) -> bool {
    PROCESS.accepts(channel)
}

#[cfg(unix)]
fn claude_missing_claim(channel: u64) -> Option<Arc<missing::ClaudeMissing>> {
    let gate = cutover::with_boot_channels(|snapshot| {
        let snapshot = snapshot?;
        if snapshot.kind(channel) != Some(RuntimeHandoffKind::ClaudeTui)
            || !snapshot.hosts_output(channel)
        {
            return None;
        }
        match snapshot.execution(channel) {
            Some(view) if !view.temporary && view.remote_owner.is_none() => {
                let permit = view.permit.ok()?;
                (permit.identity.provider() == "claude"
                    && permit.identity.raw_channel_id() == channel.to_string())
                .then(|| permit.gate())
            }
            None if matches!(snapshot.site(channel), Site::Home) => {
                Some(super::super::ownership::gate("claude"))
            }
            _ => None,
        }
    })?;
    let live = locked(&PROCESS.live);
    let live = live.get(&channel)?;
    if !Arc::ptr_eq(&live.gate, &gate) || !owned_now(&gate) || *live.stopping.borrow() {
        return None;
    }
    live.claude_missing.clone()
}

#[cfg(unix)]
pub(crate) fn has_claude_missing_claim(channel: u64) -> bool {
    locked(&PROCESS.live)
        .get(&channel)
        .is_some_and(|live| live.claude_missing.is_some())
}

#[cfg(unix)]
fn admits_claude_missing(
    channel: u64,
    pane: &str,
    retired_nonce: &str,
    installing: Option<&str>,
) -> Option<crate::services::claude::herdr_turn::handoff::MissingWriterAdmission> {
    let claim = claude_missing_claim(channel)?;
    let admission = claim.admits(channel, pane, retired_nonce, installing)?;
    claude_missing_claim(channel)
        .filter(|live| Arc::ptr_eq(live, &claim))
        .map(|_| admission)
}

#[cfg(unix)]
pub(crate) async fn claude_missing_can_start(channel: u64) -> bool {
    let Some(claim) = claude_missing_claim(channel) else {
        return false;
    };
    claim.retired_at_endpoint(channel).await
        && claude_missing_claim(channel).is_some_and(|live| Arc::ptr_eq(&live, &claim))
}

pub fn channel_startup_failure(channel: u64) -> Option<String> {
    locked(&PROCESS.startup_failures).get(&channel).cloned()
}

pub(crate) fn live_writer_can_resume(channel: u64) -> Option<bool> {
    use crate::services::tui_o::ownership::GatewayOwnership;
    locked(&PROCESS.live)
        .get(&channel)
        .map(|live| live.gate.current() != GatewayOwnership::Lost && live.running())
}

/// [`Readiness::rotation_unsettled`] of this process's writer.
pub(crate) fn rotation_unsettled(channel: u64) -> Option<usize> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(forced) = FORCED_UNSETTLED.with(std::cell::Cell::get) {
        return forced;
    }
    PROCESS.rotation_unsettled(channel)
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static FORCED_UNSETTLED: std::cell::Cell<Option<Option<usize>>> = const { std::cell::Cell::new(None) };
}

/// Reports `unsettled` for every channel on this thread until dropped, as a running actor would.
#[cfg(any(test, feature = "test-support"))]
pub fn force_unsettled_for_test(unsettled: Option<usize>) -> impl Drop {
    struct Restore(Option<Option<usize>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            FORCED_UNSETTLED.with(|cell| cell.set(self.0));
        }
    }
    Restore(FORCED_UNSETTLED.with(|cell| cell.replace(Some(unsettled))))
}

/// What hosting needs once a channel is owned; built only then, so an off or empty writer takes nothing.
pub struct HostParts<I> {
    pub io: Arc<I>,
    pub runtime_root: Option<PathBuf>,
    pub gate: Arc<OwnershipGate>,
    pub readiness: Arc<Readiness>,
}

/// Whether the gateway gate owns this writer now.
pub(super) fn owned_now(gate: &OwnershipGate) -> bool {
    gate.current().epoch().is_some()
}

/// Spawns one host per channel this bot may adopt. A missing PG gateway lease holds the
/// channels with an alarm; only the gateway gate can become Owned.
pub fn start<I: HostIo>(
    provider: ShadowProvider,
    pg_gateway: bool,
    prepare: impl FnOnce() -> HostParts<I>,
) -> Vec<JoinHandle<()>> {
    let owned = cutover::boot_ownership();
    keep_stoppable(start_managed(provider, pg_gateway, owned, prepare))
}

pub type OwnedChannels = Vec<(u64, Option<RuntimeHandoffKind>, Option<Candidate>)>;

/// One hosted channel's writer: its host task, the stop it obeys and the claim that hosts it.
pub struct ManagedWriterHandle {
    channel: u64,
    generation: u64,
    settled: Arc<AtomicBool>,
    stop: StopOnDrop,
    host: JoinHandle<()>,
    #[cfg(any(test, feature = "test-support"))]
    keep: Arc<AtomicBool>,
}

struct StopOnDrop {
    signal: watch::Sender<bool>,
    armed: bool,
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.signal.send_replace(true);
        }
    }
}

/// A writer whose host, actor and admitted POST all ended, its claim released.
#[derive(Debug, PartialEq, Eq)]
pub struct WriterStopped {
    pub channel: u64,
    pub generation: u64,
}

impl ManagedWriterHandle {
    #[cfg(any(test, feature = "test-support"))]
    pub fn channel(&self) -> u64 {
        self.channel
    }

    /// Whether the host task still runs and was not told to stop.
    #[cfg(any(test, feature = "test-support"))]
    pub fn live(&self) -> bool {
        !self.host.is_finished() && !*self.stop.signal.borrow()
    }

    /// Leaves the late reservation unsettled when this host ends, for a successor that takes it
    /// over; set before the stop is signalled.
    #[cfg(any(test, feature = "test-support"))]
    pub fn keep_reservation(&self) {
        self.keep.store(true, Ordering::SeqCst);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Leaves shutdown to the existing gateway lifecycle; the host still owns its claim.
    pub fn into_detached(mut self) -> JoinHandle<()> {
        self.stop.armed = false;
        self.host
    }

    /// Requests stop before returning the wait future; its cancellation never cancels cleanup.
    pub fn stop_and_join(
        self,
    ) -> impl Future<Output = Result<WriterStopped, String>> + Send + 'static {
        let Self {
            channel,
            generation,
            settled,
            stop,
            host,
            ..
        } = self;
        stop.signal.send_replace(true);
        let settle = tokio::spawn(async move {
            let joined = host.await;
            drop(stop);
            joined.map_err(|error| format!("writer host ended abnormally: {error}"))?;
            if !settled.load(Ordering::SeqCst) {
                return Err("writer child ended without confirmed settlement".into());
            }
            Ok(WriterStopped {
                channel,
                generation,
            })
        });
        async move { settle.await.map_err(|error| error.to_string())? }
    }
}

pub use managed_start::{prioritize_waiting_input, start_managed};

/// Resolves once the writer is told to stop; a detached writer, whose sender is gone, never is.
/// A channel not adopted before its first `init` stays Legacy's for this process.
pub(super) fn release(candidate: &Candidate, alarms: &impl AlarmSink, channel: u64, detail: &str) {
    candidate.release(channel);
    let detail = format!("adoption held: {detail}");
    stop(candidate, alarms, channel, &detail);
}

/// Names a stop by the adoption it left: a released or deferred channel's output is Legacy's, so
/// only an owned or undecided channel is held.
pub(super) fn stop(candidate: &Candidate, alarms: &impl AlarmSink, channel: u64, detail: &str) {
    if !matches!(candidate.peek(), Adoption::Released | Adoption::Deferred) {
        return hold(alarms, channel, detail);
    }
    tracing::warn!(
        channel,
        detail,
        "[tui_o] writer host left the channel to Legacy"
    );
    let detail = format!("writer host: {detail}");
    alarms.raise(channel, WriterAlarm::Released { detail });
}

async fn host_channel<I: HostIo>(
    io: Arc<I>,
    channel: u64,
    candidate: Candidate,
    provider: ShadowProvider,
    runtime_root: PathBuf,
    gate: Arc<OwnershipGate>,
    (claim, stopping): (&ReadinessClaim, watch::Receiver<bool>),
) {
    let alarms = io.alarms();
    let boot = super::boot::Trace::new(channel, Some(provider), claim.generation, 0);
    let mut bindings = None;
    let phase = boot.phase("recover");
    let recovered = claim.recover_boot(&runtime_root, &stopping, &alarms).await;
    let (status, costs) = match recovered.as_ref() {
        Some(Ok(Recovered::Store(store))) => {
            let costs = store.recovery_costs();
            ("ok", Some((costs.ledger, costs.spool, costs.spool_records)))
        }
        Some(Ok(Recovered::Fresh(_))) => ("ok", None),
        _ => ("held", None),
    };
    phase.finish_recover(status, costs);
    let Some(recovered) = recovered else {
        return;
    };
    if recovered.is_ok() {
        locked(&claim.readiness.startup_failures).remove(&channel);
    }
    let store = match recovered {
        Ok(Recovered::Store(_)) if !candidate.confirm_store() => {
            return hold(
                &alarms,
                channel,
                "Legacy took the channel before its store was seen",
            );
        }
        Ok(Recovered::Store(store)) => *store,
        Ok(Recovered::Fresh(fresh)) => {
            let phase = boot.phase("activate");
            let ids = (channel, provider);
            let started = first_init::start(
                &io,
                ids,
                &runtime_root,
                fresh,
                &candidate,
                (&gate, &stopping, claim),
            );
            let Some(started) = started.await else {
                return;
            };
            phase.finish("ok");
            bindings = Some(started.bindings);
            started.store
        }
        Err(error) => return claim.quarantine_boot(&*io, &stopping, &error.detail).await,
    };
    claim.stop_prioritizing();
    // Seeded before the port wait, so a recovered panel tick already knows O's newest post.
    let phase = boot.phase("wait_metadata");
    let metadata = fresh_input::wait_metadata(&store, &alarms, &stopping).await;
    phase.finish(if metadata == Ok(true) { "ok" } else { "held" });
    match metadata {
        Ok(true) => {}
        Ok(false) => return,
        Err(reason) => {
            claim.record_startup_failure(reason);
            return hold(&alarms, channel, reason);
        }
    }
    super::deliver::seed_last_posted(channel, store.ledger());
    let phase = boot.phase("port");
    let port = match unless_stopped(&stopping, io.port_for(channel)).await {
        Some(Ok(port)) => port,
        Some(Err(reason)) => {
            phase.finish("held");
            return hold(&alarms, channel, &reason);
        }
        None => return,
    };
    phase.finish("ok");
    let bindings = bindings.unwrap_or_else(|| io.bindings(channel, provider));
    let hosted = Hosted {
        io: &*io,
        channel,
        provider,
        runtime_root: &runtime_root,
        gate: &gate,
        claim,
        port,
        bindings,
        alarms,
        stopping,
        boot,
    };
    Box::pin(hosted.serve(store)).await;
}

/// A channel's running host: what each start of its actor needs.
struct Hosted<'a, I: HostIo> {
    boot: super::boot::Trace,
    io: &'a I,
    channel: u64,
    provider: ShadowProvider,
    runtime_root: &'a Path,
    gate: &'a Arc<OwnershipGate>,
    claim: &'a ReadinessClaim,
    port: Arc<I::Port>,
    bindings: Arc<I::Bindings>,
    alarms: I::Alarms,
    stopping: watch::Receiver<bool>,
}

impl<I: HostIo> Hosted<'_, I> {
    /// Starts one actor and returns, once it has ended, how it stopped and whether it got ready.
    async fn run(
        &self,
        store: ChannelStore,
        attempt: u32,
        producer_absent: bool,
        mut cleared: Option<ClearReply>,
    ) -> Option<(StopCause, bool)> {
        let boot = self.boot.attempt(attempt);
        let (channel, gate) = (self.channel, self.gate);
        let (port, lease) = (Arc::clone(&self.port), self.io.lease());
        // Built for each start, so a restarted actor reopens the sidecar and keeps no stale probe.
        let (repost, alarms) = (self.io.repost(channel, &port), self.alarms.clone());
        let phase = boot.phase("hosted");
        let hosted = ChannelWriter::hosted(store, Arc::clone(gate), port, lease, alarms, repost);
        // A stop during the receipt read ends this start before any actor exists.
        let mut writer = unless_stopped(&self.stopping, hosted).await?;
        phase.finish("ok");
        writer.boot = boot;
        let writer = writer.with_repost_stop(self.stopping.clone());
        let (stop_tx, stop) = watch::channel(false);
        let (resumed_tx, resumed) = watch::channel(false);
        // Each start publishes its own count; the ended actor's closed one reads as `None`.
        let (unsettled_tx, unsettled) = watch::channel(None);
        let owing = Owing::default();
        let owed = OwedView {
            published: owing.published.subscribe(),
            demand: owing.demand.clone(),
        };
        let config = WriterConfig {
            enabled: true,
            producer_absent,
        };
        let bindings = Arc::clone(&self.bindings);
        let watches = (stop, resumed_tx, unsettled_tx, owing);
        let readers = crate::services::tui_o::channel_policy::boot()
            .filter(|boot| boot.dormant(channel))
            .map(|_| ReaderConfig { dormant: true });
        let suspension = writer.suspension.clone();
        let native = self.io.native_inputs(channel, self.provider);
        let spawn = || {
            actor::native_input::spawn_native(
                &config,
                readers,
                writer,
                self.provider,
                bindings,
                watches,
                native,
            )
        };
        let (ports, spawned) = self.spawn_ports(suspension, spawn);
        let actor = spawned?;
        let watched = (resumed.clone(), unsettled, owed, self.stopping.clone());
        let readiness = &self.claim.readiness;
        readiness.track(channel, Arc::clone(gate), watched);
        let port = readiness.register_ports(channel, ports);
        let ready = AtomicBool::new(false);
        let on_resumed = || {
            ready.store(true, Ordering::SeqCst);
            if attempt > 0 {
                self.alarms.resume_pending(channel, false);
                tracing::info!(
                    channel,
                    attempt,
                    "[tui_o] writer resumed in process after a halt"
                );
            }
        };
        let watched = (gate.subscribe(), resumed, self.stopping.clone());
        let input_ready = || {
            if let Some(reply) = cleared.take() {
                let _ = reply.send(Ok(()));
            }
            self.io.input_ready(channel, self.provider);
        };
        let ended = publish(
            channel,
            self.claim,
            watched,
            (actor, &stop_tx),
            on_resumed,
            input_ready,
            &self.alarms,
        );
        let cause = ended.await;
        if !self.claim.settled.load(Ordering::SeqCst) {
            self.io.writer_unavailable(channel);
        }
        drop(stop_tx);
        readiness.close_transition(channel, port);
        cause.map(|cause| (cause, ready.load(Ordering::SeqCst)))
    }
}

/// Returns once the gate is Owned; a gate not yet acquired at startup is waited on, not held.
pub(super) async fn until_owned(gate: &OwnershipGate) {
    let mut watch = gate.subscribe();
    while watch.borrow_and_update().epoch().is_none() {
        if watch.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Publishes readiness and joins the actor on every normal exit; failed joins retain the claim.
async fn publish(
    channel: u64,
    claim: &ReadinessClaim,
    (mut gate, mut resumed, stop): Published,
    (mut actor, stop_actor): (JoinHandle<Option<StopCause>>, &watch::Sender<bool>),
    on_resumed: impl FnOnce(),
    mut input_ready: impl FnMut(),
    alarms: &impl AlarmSink,
) -> Option<StopCause> {
    let readiness = &claim.readiness;
    let mut on_resumed = Some(on_resumed);
    let mut was_ready = false;
    let ended = loop {
        let owned = gate.borrow_and_update().epoch().is_some();
        let up = *resumed.borrow_and_update();
        if up && let Some(on_resumed) = on_resumed.take() {
            on_resumed();
        }
        let ready = owned && up && !*stop.borrow();
        #[cfg(any(test, feature = "test-support"))]
        if ready && !was_ready {
            readiness.await_publication_for_test(channel).await;
        }
        readiness.set(channel, ready);
        if ready && !was_ready {
            crate::services::tui_o::store::wake_writer(channel);
            input_ready();
        }
        was_ready = ready;
        tokio::select! {
            changed = gate.changed() => if changed.is_err() {
                stop_actor.send_replace(true);
                break (&mut actor).await;
            },
            // A closed flag means the actor is returning; its task settles right after.
            changed = resumed.changed() => if changed.is_err() {
                readiness.set(channel, false);
                break (&mut actor).await;
            },
            ended = &mut actor => break ended,
            () = stopped(stop.clone()) => {
                readiness.set(channel, false);
                stop_actor.send_replace(true);
                break (&mut actor).await;
            }
        }
    };
    readiness.set(channel, false);
    ended.unwrap_or_else(|error| {
        claim.settled.store(false, Ordering::SeqCst);
        tracing::error!(channel, %error, "writer actor ended abnormally; hosting remains reserved");
        hold(alarms, channel, "writer actor ended abnormally");
        None
    })
}

/// Runs fixtures before actor startup and after an aborted actor leaves its reservation behind.
#[cfg(all(unix, any(test, feature = "test-support")))]
pub async fn after_actor_abort_for_test<T, U>(
    channel: u64,
    before_start: impl std::future::Future<Output = T>,
    after_abort: impl std::future::Future<Output = U>,
) -> (T, U) {
    let readiness = process_readiness();
    let claim = readiness
        .claim(channel)
        .expect("fixture channel already hosted");
    assert_eq!(readiness.writer_state(channel), WriterState::Starting);
    let starting = before_start.await;
    let (gate, gate_rx) = watch::channel(GatewayObservation::default());
    let (resumed, resumed_rx) = watch::channel(false);
    let (stop, stop_rx) = watch::channel(false);
    let actor = tokio::spawn(std::future::pending());
    actor.abort();
    let alarms = super::test_support::Harness::before_adoption(channel).alarms;
    publish(
        channel,
        &claim,
        (gate_rx, resumed_rx, stop_rx),
        (actor, &stop),
        || {},
        || {},
        &alarms,
    )
    .await;
    assert!(!claim.settled.load(Ordering::SeqCst));
    assert!(
        matches!(alarms.taken().as_slice(), [WriterAlarm::Halted { detail }] if detail.contains("writer actor ended abnormally"))
    );
    drop((gate, resumed));
    claim.clear(false);
    assert_ne!(readiness.writer_state(channel), WriterState::Starting);
    let aborted = after_abort.await;
    claim.release();
    locked(&readiness.startup_failures).remove(&channel);
    (starting, aborted)
}

/// A gateway stand-in for tests that drive the real host: every POST is recorded with its
/// channel, and each channel binds the one source it was given.
#[cfg(any(test, feature = "test-support"))]
#[path = "host_io_tests.rs"]
pub mod test_io;

#[cfg(all(unix, any(test, feature = "test-support")))]
pub mod first_init_test_support {
    use super::super::{adoption, binding::BindingEvent};

    pub fn only_dead_pending(
        events: &[BindingEvent],
        channel: u64,
        absent_nonce: Option<&str>,
    ) -> bool {
        super::first_init::only_dead_pending(events, channel, absent_nonce)
    }

    pub fn prelaunch_needs_absence(events: &[BindingEvent]) -> bool {
        adoption::prelaunch_needs_absence(events)
    }
}
