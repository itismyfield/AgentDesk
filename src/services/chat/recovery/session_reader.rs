use crate::config::session_hosts::{ChannelEndpoint, local_cores};
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, atomic::Ordering};

use sqlx::PgPool;
use tokio::{runtime::Handle, sync::OwnedMutexGuard};

use super::host_reconcile::{HostReconcile, reconnect_batches};
use super::hosted_attach::HostedSourceAttach;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLookup, HostedObservation, HostedRecord, HostedState, list_local_rows_pg,
};
use crate::domain::provider::ProviderKind;
use crate::services::chat::session_canonical_identity::lookup_hosted;
use crate::services::chat::session_termination::retired_recovery::{self, Recovery};
use crate::services::chat::{
    ChannelId, SharedData,
    session_transition::{SessionTransitionHost, SessionTransitionLease},
};
use crate::services::hosted_launch::{retire::Scope, unplaced::launch_in_flight};
use crate::services::session_host::{
    HostedEndpointId, HostedExecutionMatch, HostedExecutionReader, HostedPaneReading,
    HostedUnknown, NoHostedEndpoint, ServerWitness, registry,
    thread_host::{self, PolicyHost, ReattachRoute},
    thread_launch::placed_elsewhere,
    try_with_tmux_source_authority,
};
use crate::services::tui_prompt_dedupe::{admitted_hosted_source_at, hosted_listing};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reconnect {
    Published,
    AwaitingOwnClear,
    Refused,
    OutsideScope,
    Withheld,
    SourceUnproven,
    Unknown,
    Pending,
    Retired,
}

impl Reconnect {
    fn of(attach: &HostedSourceAttach, channel: u64) -> Self {
        use HostedExecutionMatch::Unknown;
        match attach {
            HostedSourceAttach::Published { bound: true, .. } => Self::Published,
            HostedSourceAttach::AwaitingClear => Self::AwaitingOwnClear,
            HostedSourceAttach::Refused(HostReconcile::Hosted(Unknown(
                HostedUnknown::ProbeFailed | HostedUnknown::NotObserved | HostedUnknown::MarkerLost,
            )))
            | HostedSourceAttach::Refused(HostReconcile::Unresolved(_)) => Self::Unknown,
            HostedSourceAttach::OutsideScope if route_unknown(channel) => Self::Unknown,
            HostedSourceAttach::OutsideScope => Self::OutsideScope,
            HostedSourceAttach::Refused(_) | HostedSourceAttach::NoBaseline => Self::Refused,
            HostedSourceAttach::SourceUnproven => Self::SourceUnproven,
            _ => Self::Withheld,
        }
    }
}

fn route_unknown(channel: u64) -> bool {
    matches!(thread_host::parent_policy(channel), PolicyHost::Unknown(_))
}

#[derive(Clone)]
struct RowResult {
    read_by_codex: bool,
    nonce: String,
    reconnect: Reconnect,
}

type Results = BTreeMap<i64, RowResult>;

#[derive(Default)]
struct Pass {
    quiet: BTreeMap<bool, QuietPass>,
    results: Results,
    holds: Option<Result<usize, String>>,
}

use crate::services::chat::pg_wakeup::{Subscription, Topic, subscribe};
struct QuietPass {
    wake: Subscription,
    node: String,
    root: Option<std::path::PathBuf>,
    endpoints: Vec<ChannelEndpoint>,
    admitted: Vec<(u64, HostedExecution, ReattachRoute, Reconnect)>,
}

type PassStore = Arc<Mutex<Pass>>;

fn pass_store() -> PassStore {
    static RECONNECTS: LazyLock<PassStore> = LazyLock::new(Default::default);
    #[cfg(any(test, feature = "test-support"))]
    if let Ok(store) = FIXTURE
        .try_with(Arc::clone)
        .or_else(|_| DEFAULT_FIXTURE.try_with(Arc::clone))
    {
        return store;
    }
    Arc::clone(&RECONNECTS)
}

fn with_pass<R>(store: &Mutex<Pass>, use_it: impl FnOnce(&mut Pass) -> R) -> R {
    use_it(&mut store.lock().unwrap_or_else(PoisonError::into_inner))
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub struct ReconnectFixture(PassStore);

#[cfg(any(test, feature = "test-support"))]
tokio::task_local! {
    static FIXTURE: PassStore;
}

#[cfg(any(test, feature = "test-support"))]
impl ReconnectFixture {
    pub fn scope<R>(&self, run: impl FnOnce() -> R) -> R {
        FIXTURE.sync_scope(self.0.clone(), run)
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static DEFAULT_FIXTURE: PassStore = PassStore::default();
    pub static PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static ATTACHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn codex_row(row: &HostedRecord) -> bool {
    matches!(row, HostedRecord::Known(record) if record.owner.provider == "codex")
}

fn owns_restart_row(shared: &SharedData, record: &HostedExecution) -> bool {
    let owner = &record.owner;
    (owner.provider == shared.provider.as_str() || shared.health_registry().is_none())
        && owner.discord_token_hash == shared.token_hash
        && crate::config::session_hosts::local_node().as_deref() == Some(owner.owner_node.as_str())
        && crate::config::runtime_root()
            .is_some_and(|root| root.to_string_lossy() == owner.runtime_root)
}

pub fn reconnect_restarted_sessions_with_shared(
    shared: &Arc<crate::services::chat::SharedData>,
    provider: &ProviderKind,
) {
    crate::logging::pg_census::path("turn_presence.rehydrate")
        .in_scope(|| reconnect_pass(shared, provider, &pass_store(), false));
}
pub fn reconnect_restarted_sessions_forced(shared: &Arc<SharedData>, provider: &ProviderKind) {
    reconnect_pass(shared, provider, &pass_store(), true);
}

fn has_hosted_execution(channel: u64, provider: &ProviderKind) -> bool {
    thread_host::execution_for(channel, provider)
        .endpoint()
        .is_some()
}

fn reconnect_pass(
    shared: &Arc<crate::services::chat::SharedData>,
    provider: &ProviderKind,
    store: &Mutex<Pass>,
    force: bool,
) {
    let codex = *provider == ProviderKind::Codex;
    let (Some(pool), Some(node), Ok(runtime)) = (
        shared.pg_pool.as_ref(),
        crate::config::session_hosts::local_node(),
        Handle::try_current(),
    ) else {
        return;
    };
    #[cfg(any(test, feature = "test-support"))]
    PASSES.with(|passes| passes.set(passes.get() + 1));
    let holds = crate::services::claude::hosted_turn::input_holds().map(|holds| holds.len());
    with_pass(store, |pass| pass.holds = Some(holds));
    let endpoints = local_cores();
    let wake = subscribe(pool, Topic::PresenceUnbound);
    let root = crate::config::runtime_root();
    let reusable = |id, record: &HostedExecution, result| {
        matches!(result, Reconnect::Published | Reconnect::AwaitingOwnClear)
            && has_hosted_execution(id, provider)
            && admission(id, record) == Some(result)
    };
    let previous = with_pass(store, |pass| pass.quiet.remove(&codex));
    if !force
        && let Some(q) = previous
        && q.node == node
        && q.root == root
        && q.endpoints == endpoints
        && q.wake.listener().ptr_eq(&wake.listener())
        && q.wake.unchanged()
        && q.admitted.iter().all(|(id, record, route, result)| {
            thread_host::reattach_route_is_current(*id, provider, route)
                && reusable(*id, record, *result)
        })
    {
        with_pass(store, |pass| pass.quiet.insert(codex, q));
        return;
    }
    let mut quiet = QuietPass {
        wake,
        node: node.clone(),
        root,
        endpoints,
        admitted: Vec::new(),
    };
    let rows = match runtime.block_on(list_local_rows_pg(
        pool,
        &node,
        &["pending", "bound", "retired"],
    )) {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "session reconnect: rows unreadable");
            return;
        }
    };

    retired_recovery::prune(&rows);
    let before = with_pass(store, |pass| pass.results.clone());
    let collected = Mutex::new((BTreeMap::new(), BTreeMap::new(), BTreeMap::new()));
    let collect = || collected.lock().unwrap_or_else(PoisonError::into_inner);
    let remember = |id, result| drop(collect().0.insert(id, result));
    let runtimes = shared
        .health_registry()
        .map(|registry| runtime.block_on(registry.all_shared_for_provider(provider)))
        .unwrap_or_default();
    let complete = |record: &HostedExecution, actor: &Arc<SharedData>| {
        if let (Some(provider), Ok(channel)) = (
            ProviderKind::from_str(&record.owner.provider),
            record.owner.channel_id.parse::<u64>(),
        ) {
            collect().2.insert(channel, (provider, actor.clone()));
        }
    };
    let run = |&row: &&HostedObservation| {
        let record = match &row.record {
            HostedRecord::Known(record) => record,
            _ => {
                let unknown = RowResult {
                    read_by_codex: codex,
                    nonce: String::new(),
                    reconnect: Reconnect::Unknown,
                };
                remember(row.session_id(), unknown);
                return;
            }
        };
        if record.owner.provider != provider.as_str() {
            return;
        }
        let nonce = record.execution_nonce.clone();
        let seen = before
            .get(&row.session_id())
            .filter(|seen| seen.nonce == nonce);
        let fresh = |reconnect| RowResult {
            read_by_codex: codex,
            nonce: nonce.clone(),
            reconnect,
        };
        let actor = if owns_restart_row(shared, record) {
            Some(shared)
        } else {
            let mut exact = runtimes
                .iter()
                .filter(|runtime| owns_restart_row(runtime, record));
            exact.next().filter(|_| exact.next().is_none())
        };
        let Some((actor, pool)) =
            actor.and_then(|actor| actor.pg_pool.as_ref().map(|pool| (actor, pool)))
        else {
            remember(row.session_id(), fresh(Reconnect::Unknown));
            return;
        };
        if record.external().is_some() && record.state == HostedState::Retired {
            return;
        }
        if record.state == HostedState::Retired {
            if runtime.block_on(retired_recovery::recover_retired(actor, pool, row, None))
                != Recovery::Retired
            {
                remember(row.session_id(), fresh(Reconnect::Withheld));
            }
            return;
        }
        let result = if let Some(seen) = seen.filter(|seen| {
            record.owner.channel_id.parse::<u64>().is_ok_and(|channel| {
                channel != 0
                    && RestartScope::new(actor, ChannelId::new(channel)).matches(record)
                    && (seen.reconnect == Reconnect::Refused
                        || reusable(channel, record, seen.reconnect))
            })
        }) {
            seen.clone()
        } else {
            fresh(reconnect_unless_pending(&runtime, pool, record, actor, row))
        };
        if result.reconnect == Reconnect::Retired {
            complete(record, actor);
            return;
        }
        if matches!(
            result.reconnect,
            Reconnect::Published | Reconnect::AwaitingOwnClear
        ) && let Ok(id) = record.owner.channel_id.parse()
            && let Some(route) = thread_host::reattach_route_for(id, &record.owner.provider)
        {
            collect().1.insert(
                row.session_id(),
                (id, (**record).clone(), route, result.reconnect),
            );
        }
        remember(row.session_id(), result);
    };
    let mut selected: Vec<_> = rows.iter().collect();
    selected.retain(|row| codex_row(&row.record) == codex);
    if !force {
        selected.iter().for_each(&run);
    } else if !reconnect_batches(&selected, &run) {
        panic!("session reconnect row panicked");
    }
    let (after, admitted, completed) = std::mem::take(&mut *collect());
    quiet.admitted = admitted.into_values().collect();
    let settled = after.len() == quiet.admitted.len();
    with_pass(store, |pass| {
        if settled {
            pass.quiet.insert(codex, quiet);
        }
        let listed = |id: &i64| rows.iter().any(|row| row.session_id() == *id);
        pass.results
            .retain(|id, result| result.read_by_codex != codex && listed(id));
        pass.results.extend(after);
    });
    for (channel, (provider, shared)) in completed {
        crate::services::chat::schedule_deferred_idle_queue_kickoff_immediate(
            shared.clone(),
            provider,
            crate::services::chat::ChannelId::new(channel),
            "hosted_root_replaced",
        );
    }
}

pub fn reconnect_unless_pending(
    runtime: &Handle,
    pool: &PgPool,
    record: &HostedExecution,
    shared: &std::sync::Arc<crate::services::chat::SharedData>,
    row: &HostedObservation,
) -> Reconnect {
    if record.state == HostedState::Pending {
        use crate::services::claude::hosted_turn::load;
        use crate::services::tui_prompt_dedupe as dedupe;
        let logical = &record.owner.logical_key;
        let Ok(id) = record.owner.channel_id.parse::<std::num::NonZeroU64>() else {
            return Reconnect::Pending;
        };
        let channel = id.get();
        let route = thread_host::reattach_route_for(channel, &record.owner.provider);
        let ours = owns_restart_row(shared, record);
        if ours && placed_elsewhere(record, route.as_ref().map(|route| &route.endpoint)) {
            if !record.is_recorded()
                && record.external().is_none()
                && !launch_in_flight(&record.execution_nonce)
                && runtime.block_on(reconnect_row(shared, pool, record, row, None))
                    == Reconnect::Retired
            {
                return Reconnect::Retired;
            }
            return Reconnect::Pending;
        }
        if record.location.is_some()
            && (record.owner.provider == "codex" || ours && record.owner.provider == "claude")
            && !dedupe::hosted_execution_listed(logical)
            && matches!(runtime.block_on(load(pool, &record.owner)), HostedLookup::Found(current) if current == *row)
        {
            let order = dedupe::hosted_listing_order(logical);
            let _listed = match order.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return Reconnect::Pending,
            };
            let nonce = &record.execution_nonce;
            try_with_tmux_source_authority(logical, |authority| {
                if record.owner.provider == "claude" {
                    dedupe::restore_hosted_execution_under_source_authority(authority, nonce);
                } else {
                    dedupe::restore_pending_codex_hosted_source(authority, channel, nonce);
                }
            });
        }
        return Reconnect::Pending;
    }
    runtime.block_on(reconnect_row(shared, pool, record, row, None))
}

struct RestartScope<'a> {
    shared: &'a SharedData,
    channel: ChannelId,
    route: Option<ReattachRoute>,
    generation: u64,
}

impl<'a> RestartScope<'a> {
    fn new(shared: &'a SharedData, channel: ChannelId) -> Self {
        Self {
            shared,
            channel,
            route: thread_host::reattach_route_for(channel.get(), shared.provider.as_str()),
            generation: shared.restart.current_generation,
        }
    }

    fn current(&self) -> bool {
        self.generation != 0
            && self.generation == self.shared.restart.current_generation
            && !self.shared.restart.shutting_down.load(Ordering::Acquire)
            && self.route_current()
    }

    fn route_current(&self) -> bool {
        self.route.as_ref().is_some_and(|route| {
            thread_host::reattach_route_is_current(self.channel.get(), &self.shared.provider, route)
        })
    }

    fn matches(&self, record: &HostedExecution) -> bool {
        let owner = &record.owner;
        let Some(route) = &self.route else {
            return false;
        };
        let endpoint = &route.endpoint;
        record.state == HostedState::Bound
            && owns_restart_row(self.shared, record)
            && owner.channel_id == self.channel.to_string()
            && owner.owner_node == endpoint.execution_node
            && record
                .location
                .as_ref()
                .is_some_and(|at| at.is_at(endpoint.location_fields(), &endpoint.session_name))
    }

    async fn publish(
        &self,
        pool: &PgPool,
        row: &HostedObservation,
        record: &HostedExecution,
        ready: Reconnect,
    ) -> bool {
        retired_recovery::current(pool, row).await.is_ok()
            && self.ready(record) == Some(ready)
            && !self.shared.restart.shutting_down.load(Ordering::Acquire)
            && self.route.clone().is_some_and(|route| {
                thread_host::record_reconnected(self.channel.get(), &self.shared.provider, route)
            })
    }

    fn ready(&self, record: &HostedExecution) -> Option<Reconnect> {
        if !self.matches(record) || !self.route_current() {
            return None;
        }
        admission(self.channel.get(), record)
    }
}

pub(in crate::services::chat) fn admission(
    channel: u64,
    record: &HostedExecution,
) -> Option<Reconnect> {
    let logical = &record.owner.logical_key;
    let nonce = &record.execution_nonce;
    if admitted_hosted_source_at(channel, logical, nonce) {
        return Some(Reconnect::Published);
    }
    if record.owner.provider != "claude" {
        return None;
    }
    let order = crate::services::tui_prompt_dedupe::hosted_listing_order(logical);
    let listed = order
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let cleared = crate::services::session_host::with_tmux_source_authority(logical, |_| {
        hosted_listing(logical).is_some_and(|(current, yes)| yes && current == *nonce)
            && !crate::services::session_host::execution_closing(nonce)
            && crate::services::claude::hosted_turn::awaited_clear(channel, logical, nonce)
                .is_some()
    });
    drop(listed);
    cleared.then_some(Reconnect::AwaitingOwnClear)
}

struct RestartReader<'a> {
    reader: &'a (dyn HostedExecutionReader + Send + Sync),
    scope: &'a RestartScope<'a>,
    record: &'a HostedExecution,
}

impl HostedExecutionReader for RestartReader<'_> {
    fn endpoint(&self) -> Option<&HostedEndpointId> {
        self.reader.endpoint()
    }

    fn read_pane(&self, pane: &str) -> HostedPaneReading {
        self.reader.read_pane(pane)
    }

    fn read_pane_with_peer(&self, pane: &str) -> (HostedPaneReading, Option<ServerWitness>) {
        self.reader.read_pane_with_peer(pane)
    }

    fn reconnect_scope_matches(&self) -> bool {
        self.scope.matches(self.record)
    }

    fn reconnect_scope_is_current(&self) -> bool {
        self.scope.current() && self.reconnect_scope_matches()
    }
}

async fn reconnect_row(
    shared: &Arc<SharedData>,
    pool: &PgPool,
    record: &HostedExecution,
    row: &HostedObservation,
    requested: Option<Arc<OwnedMutexGuard<()>>>,
) -> Reconnect {
    let settle_old = requested.is_none();
    let Ok(id) = record.owner.channel_id.parse::<u64>() else {
        return Reconnect::Unknown;
    };
    if id == 0 {
        return Reconnect::Unknown;
    }
    let channel = ChannelId::new(id);
    let scope = RestartScope::new(shared, channel);
    if !owns_restart_row(shared, record) {
        return Reconnect::Refused;
    }
    if !settle_old && !scope.matches(record) {
        return Reconnect::of(&HostedSourceAttach::OutsideScope, id);
    }
    let transition = match requested.as_ref() {
        Some(held) => SessionTransitionLease::borrow(shared.as_ref(), channel, held),
        None => SessionTransitionLease::try_acquire(shared.as_ref(), channel),
    };
    let Ok(transition) = transition else {
        return Reconnect::Withheld;
    };
    let already_admitted = scope.ready(record);
    let result = if let Some(ready) = already_admitted {
        ready
    } else {
        if retired_recovery::current(pool, row).await.is_err() {
            return Reconnect::Withheld;
        }
        #[cfg(any(test, feature = "test-support"))]
        ATTACHES.with(|attaches| attaches.set(attaches.get() + 1));
        let read = registry::reader_of(record);
        let reader = RestartReader {
            reader: read.as_deref().unwrap_or(&NoHostedEndpoint),
            scope: &scope,
            record,
        };
        use super::hosted_attach::attach_restarted_hosted_source;
        #[cfg(any(test, feature = "test-support"))]
        let attached = match shared.attach_restarted_hosted_source {
            Some(attach) => attach(pool, row, id, &reader).await,
            None => attach_restarted_hosted_source(pool, row, id, &reader).await,
        };
        #[cfg(not(any(test, feature = "test-support")))]
        let attached = attach_restarted_hosted_source(pool, row, id, &reader).await;
        if settle_old
            && !record.is_recorded()
            && matches!(
                attached,
                HostedSourceAttach::Refused(HostReconcile::Missing)
            )
        {
            return match registry::retire(pool, row, Scope::Missing).await {
                Ok(_) => Reconnect::Retired,
                Err(error) => {
                    tracing::warn!(?error, "missing hosted execution could not be retired");
                    Reconnect::Withheld
                }
            };
        }
        let result = Reconnect::of(&attached, id);
        if !matches!(result, Reconnect::Published | Reconnect::AwaitingOwnClear) {
            tracing::info!(channel_id = id, provider = %record.owner.provider, ?attached, "session reconnect after restart");
        }
        result
    };
    let ready = matches!(result, Reconnect::Published | Reconnect::AwaitingOwnClear);
    let wake = settle_old
        && ready
        && (already_admitted.is_none() || !has_hosted_execution(id, &shared.provider));
    if ready && !scope.publish(pool, row, record, result).await {
        if already_admitted.is_none() {
            crate::services::tui_prompt_dedupe::rollback_hosted_reconnect(
                &record.owner.logical_key,
                &record.execution_nonce,
                id,
            );
        }
        return Reconnect::Withheld;
    }
    drop(transition);
    drop(requested);
    if result == Reconnect::Published && already_admitted.is_none() {
        tracing::info!(channel_id = id, provider = %record.owner.provider, reason = "live_reconnected", "session reconnect after restart");
    }
    if wake && scope.ready(record) == Some(result) {
        wake_first_input(shared, channel).await;
    }
    result
}

async fn wake_first_input(shared: &Arc<SharedData>, channel: ChannelId) {
    use crate::services::chat::queue::input_owner::closed::{closed, owned, wake_waiting_owner};
    if shared.mailbox_peek(channel).is_none() {
        return;
    }
    if owned(shared, channel).await {
        wake_waiting_owner(shared, channel).await;
    } else {
        closed(shared, &shared.provider, channel, "hosted_reattached");
    }
}

pub async fn first_input_waits(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> bool {
    first_input_waits_with_transition(shared, provider, channel, None).await
}

pub(in crate::services::chat) async fn first_input_waits_with_transition(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    transition: Option<&Arc<OwnedMutexGuard<()>>>,
) -> bool {
    provider == &shared.provider
        && first_input(shared, channel, transition, false)
            .await
            .is_err()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirstInputHold {
    Reconnect,
    SourceUnproven,
}

pub async fn first_input(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    transition: Option<&Arc<OwnedMutexGuard<()>>>,
    allow_resident: bool,
) -> Result<Option<Box<HostedExecution>>, FirstInputHold> {
    use FirstInputHold::Reconnect as Wait;
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Ok(None);
    };
    let provider = &shared.provider;
    let scope = RestartScope::new(shared, channel);
    if match &scope.route {
        Some(route) => {
            crate::config::session_hosts::local_node().as_deref()
                != Some(route.endpoint.execution_node.as_str())
        }
        None => !route_unknown(channel.get()),
    } {
        return Ok(None);
    }
    let channel_text = channel.to_string();
    let row = match lookup_hosted(pool, &shared.token_hash, provider.as_str(), &channel_text).await
    {
        HostedLookup::Found(row) => row,
        HostedLookup::Missing => return Ok(None),
        HostedLookup::Unknown(_) | HostedLookup::Conflict(_) => return Err(Wait),
    };
    let record = match &row.record {
        HostedRecord::Known(record) if record.state == HostedState::Bound => record,
        HostedRecord::Legacy | HostedRecord::Known(_) => return Ok(None),
        HostedRecord::Unknown(_) => return Err(Wait),
    };
    if record.owner.provider != provider.as_str()
        || record.owner.channel_id != channel_text
        || !owns_restart_row(shared, record)
    {
        return Ok(None);
    }
    if scope.route.is_none() {
        return Err(Wait);
    }
    if !scope.matches(record) {
        return Ok(None);
    }
    if !scope.route_current() {
        return if route_unknown(channel.get()) {
            Err(Wait)
        } else {
            Ok(None)
        };
    }
    let free = || shared.transition_locks().lock(channel).try_lock_owned();
    let held = transition.cloned().or_else(|| free().ok().map(Arc::new));
    let Some(held) = held else {
        let held = shared
            .transition_locks()
            .acquire(channel)
            .await
            .map_err(|_| Wait)?;
        let held = Arc::new(held);
        return Box::pin(first_input(shared, channel, Some(&held), allow_resident)).await;
    };
    SessionTransitionLease::borrow(shared.as_ref(), channel, &held).map_err(|_| Wait)?;
    if allow_resident
        && scope.current()
        && crate::services::chat::agy_delivery::resident_ready(provider, channel.get(), record)
    {
        retired_recovery::current(pool, &row)
            .await
            .map_err(|_| Wait)?;
        return scope.current().then(|| Some(record.clone())).ok_or(Wait);
    }
    if let Some(ready) = scope.ready(record) {
        return (has_hosted_execution(channel.get(), provider)
            || scope.publish(pool, &row, record, ready).await)
            .then_some(None)
            .ok_or(Wait);
    }
    let shared = shared.clone();
    let pool = pool.clone();
    let runtime = Handle::current();
    let result = tokio::task::spawn_blocking(move || {
        let HostedRecord::Known(record) = &row.record else {
            return Reconnect::Unknown;
        };
        runtime.block_on(reconnect_row(&shared, &pool, record, &row, Some(held)))
    })
    .await;
    match result {
        Ok(Reconnect::SourceUnproven) => Err(FirstInputHold::SourceUnproven),
        Ok(Reconnect::Withheld | Reconnect::Unknown | Reconnect::OutsideScope) | Err(_) => {
            Err(Wait)
        }
        Ok(_) => Ok(None),
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct ReconnectCounts {
    pub channels: usize,
    pub published: usize,
    pub withheld: usize,
    pub unknown: usize,
    pub pending: usize,
}

type HeldInputs = Option<Result<usize, String>>;

pub fn local_reconnect_health() -> Option<(ReconnectCounts, HeldInputs)> {
    if local_cores().is_empty() {
        return None;
    }
    Some(with_pass(&pass_store(), |pass| {
        (counts_for(pass), pass.holds.clone())
    }))
}

#[cfg(any(test, feature = "test-support"))]
pub fn reconnect_counts() -> ReconnectCounts {
    with_pass(&pass_store(), |pass| counts_for(pass))
}

fn counts_for(pass: &Pass) -> ReconnectCounts {
    let mut counts = ReconnectCounts {
        channels: pass.results.len(),
        ..ReconnectCounts::default()
    };
    for result in pass.results.values() {
        match result.reconnect {
            Reconnect::Published | Reconnect::AwaitingOwnClear => counts.published += 1,
            Reconnect::Retired => {}
            Reconnect::Refused
            | Reconnect::OutsideScope
            | Reconnect::Withheld
            | Reconnect::SourceUnproven => counts.withheld += 1,
            Reconnect::Unknown => counts.unknown += 1,
            Reconnect::Pending => counts.pending += 1,
        }
    }
    counts
}
