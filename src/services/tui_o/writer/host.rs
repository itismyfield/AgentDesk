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
use crate::services::tui_o::store::{ChannelStore, OStore};

pub(super) struct Waiting<'a, I: HostIo> {
    pub(super) io: &'a I,
    pub(super) channel: u64,
    pub(super) provider: ShadowProvider,
    pub(super) candidate: &'a Candidate,
    pub(super) gate: &'a OwnershipGate,
    pub(super) store: &'a OStore,
    pub(super) log: &'a I::Bindings,
}

mod activation_io;
mod child_retirement;
pub(super) mod first_init;
#[cfg(unix)]
mod first_use;
mod fresh_input;
mod managed_start;
mod missing;
#[cfg(unix)]
pub use missing::MissingEligibility;
mod recover;
mod restart;
type ClearReply = oneshot::Sender<Result<(), String>>;
pub use super::actor::native_input::RepostTurn;
use super::actor::native_input::{hold, stopped, unless_stopped};
pub use activation_io::FencedFacts;
pub use child_retirement::{ChildStores, drain_for_release, drained, keep_stoppable, no_debt};
pub use fresh_input::initial_fresh_refusal;
pub(super) use managed_start::BootRetry;
use recover::Recovered;

pub trait HostIo: Send + Sync + 'static {
    type Port: DiscordPort;
    type Lease: DeliveryLease + 'static;
    type Alarms: AlarmSink + Clone + 'static;
    type Bindings: BindingEvents;
    fn presence_due(&self) -> impl FnMut() -> bool + Send + 'static {
        || true
    }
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
    fn writer_unavailable(&self, channel: u64) {
        self.lease().writer_unavailable(channel);
    }
    fn alarms(&self) -> Self::Alarms;
    fn bindings(&self, channel: u64, provider: ShadowProvider) -> Arc<Self::Bindings>;
    fn late_adopt_enabled(&self) -> bool {
        false
    }
    fn activation_facts(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> impl Future<Output = Result<ActivationFacts, String>> + Send;
    fn intake_fence(
        &self,
        _channel: u64,
        _provider: ShadowProvider,
    ) -> impl Future<Output = Result<FencedFacts, String>> + Send {
        std::future::ready(Err("this host has no intake fence".into()))
    }
    fn prelaunch_fence(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> impl Future<Output = Result<FencedFacts, String>> + Send {
        self.intake_fence(channel, provider)
    }
    fn intake_busy(&self, channel: u64) -> impl Future<Output = bool> + Send;
    fn adopted(&self, channel: u64, provider: ShadowProvider) {
        self.pane_adopted(channel, provider);
    }
    fn pane_adopted(&self, _channel: u64, _provider: ShadowProvider) {}
    fn input_ready(&self, channel: u64, provider: ShadowProvider) {
        let _ = (channel, provider);
    }
    fn repost(&self, _channel: u64, _port: &Arc<Self::Port>) -> Option<RepostTurn<Self>> {
        None
    }
}

#[derive(Default)]
pub struct Readiness {
    hosted: Mutex<BTreeMap<u64, HostSlot>>,
    ready: Mutex<BTreeSet<u64>>,
    live: Mutex<BTreeMap<u64, Live>>,
    startup_failures: Mutex<BTreeMap<u64, StartupFailure>>,
    claims: AtomicU64,
    #[cfg(any(test, feature = "test-support"))]
    publication_pauses: Mutex<BTreeMap<u64, managed_start::PublicationPause>>,
}

struct StartupFailure {
    detail: String,
    project: Option<(uuid::Uuid, &'static str)>,
    attempts: u8,
}

struct HostSlot {
    kind: RuntimeHandoffKind,
    stop: (watch::Sender<bool>, watch::Receiver<bool>),
    generation: u64,
    boot: Option<managed_start::BootPriority>,
}

struct ReadinessClaim {
    readiness: Arc<Readiness>,
    channel: u64,
    generation: u64,
    settled: Arc<AtomicBool>,
}

impl ReadinessClaim {
    fn release(self) {
        self.clear(true);
    }

    fn record_startup_failure(&self, detail: &str, project: Option<(uuid::Uuid, &'static str)>) {
        let mut failures = locked(&self.readiness.startup_failures);
        let attempts = failures
            .get(&self.channel)
            .filter(|last| last.project == project && last.detail == detail)
            .map_or(1, |last| last.attempts.saturating_add(1));
        failures.insert(
            self.channel,
            StartupFailure {
                detail: detail.to_owned(),
                project,
                attempts,
            },
        );
        drop(failures);
        crate::services::tui_o::store::wake_writer(self.channel);
    }
}

impl Drop for ReadinessClaim {
    fn drop(&mut self) {
        self.clear(false);
    }
}

struct Live {
    gate: Arc<OwnershipGate>,
    resumed: watch::Receiver<bool>,
    owed: OwedView,
    stopping: watch::Receiver<bool>,
    clear_blocked: Option<mpsc::Sender<ClearReply>>,
    halted_fresh: bool,
    claude_missing: Option<Arc<missing::ClaudeMissing>>,
}

impl Live {
    fn running(&self) -> bool {
        !*self.stopping.borrow() && self.resumed.has_changed().is_ok()
    }
}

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
    pub fn project_start_failure(&self, channel: u64, run: uuid::Uuid) -> Option<&'static str> {
        let failures = locked(&self.startup_failures);
        let failure = failures.get(&channel)?;
        let (id, why) = failure.project?;
        (id == run && failure.attempts >= 3).then_some(why)
    }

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

    fn claim(self: &Arc<Self>, channel: u64, kind: RuntimeHandoffKind) -> Option<ReadinessClaim> {
        let mut hosted = locked(&self.hosted);
        if hosted.contains_key(&channel) {
            return None;
        }
        let generation = self.claims.fetch_add(1, Ordering::SeqCst) + 1;
        hosted.insert(
            channel,
            HostSlot {
                kind,
                stop: watch::channel(false),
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
        self.claim_kind_for_test(channel, RuntimeHandoffKind::ClaudeTui)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn claim_kind_for_test(
        self: &Arc<Self>,
        channel: u64,
        kind: RuntimeHandoffKind,
    ) -> impl Drop + use<> {
        struct Release(Option<ReadinessClaim>);
        impl Drop for Release {
            fn drop(&mut self) {
                self.0.take().unwrap().release();
            }
        }
        Release(Some(
            self.claim(channel, kind)
                .expect("channel has no writer claim"),
        ))
    }

    pub fn hosted_kind(&self, channel: u64) -> Option<RuntimeHandoffKind> {
        locked(&self.hosted).get(&channel).map(|slot| slot.kind)
    }

    pub fn is_hosted(&self, channel: u64) -> bool {
        locked(&self.hosted).contains_key(&channel)
    }

    pub async fn retire(&self, channel: u64) {
        let stop = locked(&self.hosted)
            .get(&channel)
            .map(|slot| slot.stop.0.clone());
        if let Some(stop) = stop {
            stop.send_replace(true);
            stop.closed().await;
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn hosted_under(&self, channel: u64, gate: &Arc<OwnershipGate>) -> bool {
        let live = locked(&self.live);
        live.get(&channel)
            .is_some_and(|live| Arc::ptr_eq(&live.gate, gate))
    }

    fn track(&self, channel: u64, gate: Arc<OwnershipGate>, (resumed, owed, stopping): Watched) {
        let live = Live {
            gate,
            resumed,
            owed,
            stopping,
            clear_blocked: None,
            halted_fresh: false,
            claude_missing: None,
        };
        locked(&self.live).insert(channel, live);
    }

    pub(crate) fn writer_state(&self, channel: u64) -> WriterState {
        self.writer_state_for(channel, None, None)
    }

    pub(crate) fn writer_state_for(
        &self,
        channel: u64,
        kind: Option<RuntimeHandoffKind>,
        expected: Option<&Arc<OwnershipGate>>,
    ) -> WriterState {
        let hosted = locked(&self.hosted);
        let live = locked(&self.live);
        match live.get(&channel) {
            _ if hosted
                .get(&channel)
                .is_some_and(|slot| kind.is_some_and(|k| k != slot.kind)) =>
            {
                WriterState::Starting
            }
            _ if locked(&self.startup_failures).contains_key(&channel) => WriterState::Failed,
            None if hosted.contains_key(&channel) => WriterState::Starting,
            None => WriterState::Absent,
            Some(live) if *live.stopping.borrow() || live.clear_blocked.is_some() => {
                WriterState::Down
            }
            Some(live)
                if expected.is_none_or(|gate| Arc::ptr_eq(gate, &live.gate))
                    && live.resumed.has_changed().is_ok()
                    && *live.resumed.borrow()
                    && owned_now(&live.gate)
                    && self.is_ready(channel) =>
            {
                WriterState::Ready
            }
            Some(_) => WriterState::Starting,
        }
    }

    pub fn accepts_kind(&self, channel: u64, kind: RuntimeHandoffKind) -> bool {
        self.writer_state_for(channel, Some(kind), None) == WriterState::Ready
    }

    pub fn accepts(&self, channel: u64) -> bool {
        self.writer_state(channel) == WriterState::Ready
    }

    pub fn undelivered(&self, channel: u64) -> Option<OwedView> {
        let live = locked(&self.live);
        Some(live.get(&channel)?.owed.clone())
    }

    pub async fn undelivered_after(
        &self,
        channel: u64,
        limit: std::time::Duration,
    ) -> Option<Undelivered> {
        let view = self.undelivered(channel)?;
        let mut published = view.published;
        let wanting = view.demand.want();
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

    #[cfg(any(test, feature = "test-support"))]
    pub fn track_owed_for_test(&self, channel: u64, owed: OwedView) {
        let gate = Arc::new(OwnershipGate::default());
        self.track(
            channel,
            gate,
            (watch::channel(false).1, owed, watch::channel(false).1),
        );
    }
}

type Published = (
    watch::Receiver<GatewayObservation>,
    watch::Receiver<bool>,
    watch::Receiver<bool>,
);

type Watched = (watch::Receiver<bool>, OwedView, watch::Receiver<bool>);

static PROCESS: LazyLock<Arc<Readiness>> = LazyLock::new(|| {
    install_fresh_start_checks();
    Arc::default()
});

pub(in crate::services::tui_o) fn install_fresh_start_checks() {
    #[cfg(unix)]
    crate::services::claude::hosted_turn::handoff::install_missing_writer_checks(
        has_claude_missing_claim,
        admits_claude_missing,
    );
    crate::services::codex::fresh_start::install(initial_fresh_refusal);
}

pub fn process_readiness() -> Arc<Readiness> {
    Arc::clone(&PROCESS)
}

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
) -> Option<crate::services::claude::hosted_turn::handoff::MissingWriterAdmission> {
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
    locked(&PROCESS.startup_failures)
        .get(&channel)
        .map(|failure| failure.detail.clone())
}

pub(crate) fn live_writer_can_resume(channel: u64) -> Option<bool> {
    use crate::services::tui_o::ownership::GatewayOwnership;
    locked(&PROCESS.live)
        .get(&channel)
        .map(|live| live.gate.current() != GatewayOwnership::Lost && live.running())
}

pub struct HostParts<I> {
    pub io: Arc<I>,
    pub runtime_root: Option<PathBuf>,
    pub gate: Arc<OwnershipGate>,
    pub readiness: Arc<Readiness>,
}

pub(super) fn owned_now(gate: &OwnershipGate) -> bool {
    gate.current().epoch().is_some()
}

pub fn start<I: HostIo>(
    provider: ShadowProvider,
    pg_gateway: bool,
    prepare: impl FnOnce() -> HostParts<I>,
) -> Vec<JoinHandle<()>> {
    let owned = cutover::boot_ownership();
    keep_stoppable(start_managed(provider, pg_gateway, owned, prepare))
}

pub type OwnedChannels = Vec<(u64, Option<RuntimeHandoffKind>, Option<Candidate>)>;

pub struct ManagedWriterHandle {
    channel: u64,
    generation: u64,
    intake_busy: Box<dyn Fn() -> futures::future::BoxFuture<'static, bool> + Send + Sync>,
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

    #[cfg(any(test, feature = "test-support"))]
    pub fn live(&self) -> bool {
        !self.host.is_finished() && !*self.stop.signal.borrow()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn keep_reservation(&self) {
        self.keep.store(true, Ordering::SeqCst);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn into_detached(mut self) -> JoinHandle<()> {
        self.stop.armed = false;
        self.host
    }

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

pub(super) fn release(candidate: &Candidate, alarms: &impl AlarmSink, channel: u64, detail: &str) {
    candidate.release(channel);
    let detail = format!("adoption held: {detail}");
    stop(candidate, alarms, channel, &detail);
}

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
    #[cfg(unix)]
    {
        let at = (runtime_root.as_path(), &candidate, &gate);
        let watch = (&*claim.readiness, &stopping);
        let wait = first_use::wait(&*io, (channel, provider), at, watch);
        if unless_stopped(&stopping, wait).await.is_none() {
            return;
        }
    }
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
    locked(&claim.readiness.startup_failures).remove(&channel);
    if cutover::with_boot_channels(|boot| boot.is_some_and(|b| b.take_first_wake(channel))) {
        io.adopted(channel, provider);
    }
    claim.stop_prioritizing();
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
        io,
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

struct Hosted<'a, I: HostIo> {
    boot: super::boot::Trace,
    io: Arc<I>,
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
        let (repost, alarms) = (self.io.repost(channel, &port), self.alarms.clone());
        let phase = boot.phase("hosted");
        let hosted = ChannelWriter::hosted(store, Arc::clone(gate), port, lease, alarms, repost);
        let mut writer = unless_stopped(&self.stopping, hosted).await?;
        phase.finish("ok");
        writer.boot = boot;
        let writer = writer.with_repost_stop(self.stopping.clone());
        let (stop_tx, stop) = watch::channel(false);
        let (resumed_tx, resumed) = watch::channel(false);
        let io = self.io.clone();
        let provider = self.provider;
        let owing = Owing {
            producer_absent: Some(Box::new(move || {
                let io = io.clone();
                Box::pin(async move {
                    missing::read_missing_producer(io.as_ref(), channel, provider)
                        .await
                        .is_some_and(|p| p.presence == super::ProducerPresence::Absent)
                })
            })),
            ..Owing::default()
        };
        let owed = OwedView {
            published: owing.published.subscribe(),
            demand: owing.demand.clone(),
        };
        let config = WriterConfig {
            enabled: true,
            producer_absent,
        };
        let bindings = Arc::clone(&self.bindings);
        let watches = (stop, resumed_tx, owing);
        let readers = crate::services::tui_o::channel_policy::boot()
            .filter(|boot| boot.dormant(channel))
            .map(|_| ReaderConfig { dormant: true });
        let native = self.io.native_inputs(channel, self.provider);
        let actor = actor::native_input::spawn_native(
            &config,
            readers,
            writer,
            self.provider,
            bindings,
            watches,
            native,
        )?;
        let watched = (resumed.clone(), owed, self.stopping.clone());
        let readiness = &self.claim.readiness;
        readiness.track(channel, Arc::clone(gate), watched);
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
        cause.map(|cause| (cause, ready.load(Ordering::SeqCst)))
    }
}

pub(super) async fn until_owned(gate: &OwnershipGate) {
    let mut watch = gate.subscribe();
    while watch.borrow_and_update().epoch().is_none() {
        if watch.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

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

#[cfg(all(unix, any(test, feature = "test-support")))]
pub async fn after_actor_abort_for_test<T, U>(
    channel: u64,
    before_start: impl std::future::Future<Output = T>,
    after_abort: impl std::future::Future<Output = U>,
) -> (T, U) {
    let readiness = process_readiness();
    let claim = readiness
        .claim(channel, RuntimeHandoffKind::ClaudeTui)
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
