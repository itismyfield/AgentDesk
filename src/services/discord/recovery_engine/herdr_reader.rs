//! The restart pass over this node's Herdr rows. Every pane reading goes through the session host's
//! recover port on one server; nothing here writes a pane.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, atomic::Ordering};

use sqlx::PgPool;
use tokio::{runtime::Handle, sync::OwnedMutexGuard};

use super::herdr_attach::HerdrSourceAttach;
use super::host_reconcile::{HostReconcile, reconcile_hosted};
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLookup, HostedLookupKey, HostedObservation, HostedRecord, HostedState,
    list_local_rows_pg, list_local_unplaced_pending_pg, load_hosted_execution_pg,
};
use crate::services::discord::herdr_terminate::root_replaced::{
    self, Recovery, RootReplacedCandidate, missing_marker,
};
use crate::services::discord::{
    ChannelId, SharedData,
    session_transition::{SessionTransitionHost, SessionTransitionLease},
};
use crate::services::herdr_launch::retire::Scope;
use crate::services::provider::ProviderKind;
use crate::services::session_host::{
    HerdrEndpointId, HerdrExecutionMatch, HerdrExecutionReader, HerdrPaneReading, HerdrUnknown,
    NoHerdrEndpoint, ServerWitness, SocketHerdrReader, herdr_endpoints, registry,
    thread_host::{self, PolicyHost, ReattachRoute},
};
use crate::services::tui_prompt_dedupe::{admitted_herdr_source_at, herdr_listing};

/// Captures the exact registered reader before its blocking observation moves to another thread.
pub struct RootReplacedProbe {
    row: HostedObservation,
    reader: SocketHerdrReader,
}
pub fn prepare_root_replaced_candidate(
    row: &HostedObservation,
) -> Result<RootReplacedProbe, String> {
    let HostedRecord::Known(record) = &row.record else {
        return Err("unknown execution".into());
    };
    if record.state != HostedState::Bound {
        return Err("execution is not Bound".into());
    }
    let reader = SocketHerdrReader::of(record).ok_or("registered target unavailable")?;
    Ok(RootReplacedProbe {
        row: row.clone(),
        reader,
    })
}
impl RootReplacedProbe {
    pub fn observe(self) -> Result<Option<RootReplacedCandidate>, String> {
        let verdict = reconcile_hosted(&HostedLookup::Found(self.row.clone()), &self.reader);
        if verdict.admits_reconnect() {
            return Ok(None);
        }
        let attach = HerdrSourceAttach::Refused(verdict);
        let candidate = RootReplacedCandidate::from_refusal(&self.row, &attach)
            .ok_or_else(|| format!("pane does not prove RootReplaced: {attach:?}"))?;
        if let HostedRecord::Known(record) = &self.row.record {
            // Reuse the restart refusal's nonce-guarded admission revocation.
            crate::services::tui_prompt_dedupe::withhold_herdr_execution(
                &record.owner.logical_key,
                Some(&record.execution_nonce),
            );
        }
        Ok(Some(candidate))
    }
}

/// One row's result in the restart pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reconnect {
    Published,
    AwaitingOwnClear,
    /// Refused on what was read; tried again only for a new execution.
    Refused,
    OutsideScope,
    /// Refused for now; read again on the next pass.
    Withheld,
    SourceUnproven,
    Unknown,
    /// Left to its next turn; nothing is launched or attached here.
    Pending,
    RootReplaced,
    Retired,
}

impl Reconnect {
    fn of(attach: &HerdrSourceAttach, channel: u64) -> Self {
        use HerdrExecutionMatch::{Mismatch, Unknown};
        match attach {
            HerdrSourceAttach::Published { bound: true, .. } => Self::Published,
            HerdrSourceAttach::AwaitingClear => Self::AwaitingOwnClear,
            HerdrSourceAttach::Refused(HostReconcile::Herdr(Mismatch(
                crate::services::session_host::HerdrMismatch::RootReplaced,
            ))) => Self::RootReplaced,
            HerdrSourceAttach::Refused(HostReconcile::Herdr(Unknown(
                HerdrUnknown::ProbeFailed | HerdrUnknown::NotObserved | HerdrUnknown::MarkerLost,
            )))
            | HerdrSourceAttach::Refused(HostReconcile::Unresolved(_)) => Self::Unknown,
            HerdrSourceAttach::OutsideScope if route_unknown(channel) => Self::Unknown,
            HerdrSourceAttach::OutsideScope => Self::OutsideScope,
            HerdrSourceAttach::Refused(_) | HerdrSourceAttach::NoBaseline => Self::Refused,
            HerdrSourceAttach::SourceUnproven => Self::SourceUnproven,
            _ => Self::Withheld,
        }
    }
}

fn route_unknown(channel: u64) -> bool {
    matches!(thread_host::parent_policy(channel), PolicyHost::Unknown(_))
}

/// One sessions row: whether a Codex pass read it, the execution it read and its result.
#[derive(Clone)]
struct RowResult {
    read_by_codex: bool,
    nonce: String,
    reconnect: Reconnect,
    candidate: Option<RootReplacedCandidate>,
}

type Results = BTreeMap<i64, RowResult>;

/// The latest pass: its result per sessions row with the execution it read, and the input holds
/// it counted.
#[derive(Default)]
struct Pass {
    quiet: BTreeMap<bool, QuietPass>,
    results: Results,
    holds: Option<Result<usize, String>>,
}

use crate::services::discord::pg_wakeup::{Subscription, Topic, subscribe};
struct QuietPass {
    wake: Subscription,
    node: String,
    root: Option<std::path::PathBuf>,
    endpoints: &'static crate::services::session_host::herdr_registry::HerdrRegistry,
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
    /// Passes on this thread that got past the endpoint switch.
    pub static PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Restart attaches this thread's passes ran.
    pub static ATTACHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether a Codex pass reads `row`; every other row, an unreadable one included, is the
/// Claude pass's.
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

/// After a restart, reconnects this node's Bound Herdr rows of `provider`'s pass; a settled one is
/// not read again. Without a local endpoint, or in the Codex pass off Herdr, it reads nothing.
pub fn reconnect_restarted_herdr_with_shared(
    shared: &Arc<crate::services::discord::SharedData>,
    provider: &ProviderKind,
) {
    crate::logging::pg_census::path("turn_presence.rehydrate")
        .in_scope(|| reconnect_pass(shared, provider, &pass_store(), false));
}
pub fn reconnect_restarted_herdr_forced(shared: &Arc<SharedData>, provider: &ProviderKind) {
    reconnect_pass(shared, provider, &pass_store(), true);
}

fn has_herdr_execution(channel: u64, provider: &ProviderKind) -> bool {
    thread_host::execution_for(channel, provider)
        .endpoint()
        .is_some()
}

fn reconnect_pass(
    shared: &Arc<crate::services::discord::SharedData>,
    provider: &ProviderKind,
    store: &Mutex<Pass>,
    force: bool,
) {
    let codex = *provider == ProviderKind::Codex;
    let hosts = registry::local_hosts(
        !codex || crate::services::turn_host::herdr_turn_switched_on_for(provider),
    );
    if hosts.is_empty() {
        return;
    }
    #[cfg(any(test, feature = "test-support"))]
    PASSES.with(|passes| passes.set(passes.get() + 1));
    // Counted here, off the async runtime, so a health request reads no hold files.
    let holds = crate::services::claude::herdr_turn::input_holds().map(|holds| holds.len());
    with_pass(store, |pass| pass.holds = Some(holds));
    // A hold left by the previous process may wait with no input to run its pass.
    crate::services::claude::herdr_turn::warn_long_in_flight_holds();
    let (Some(pool), Some(node), Ok(runtime)) = (
        shared.pg_pool.as_ref(),
        crate::config::session_hosts::local_node(),
        Handle::try_current(),
    ) else {
        return;
    };
    let wake = subscribe(pool, Topic::PresenceUnbound);
    let root = crate::config::runtime_root();
    let endpoints = herdr_endpoints();
    let reusable = |id, record: &HostedExecution, result| {
        has_herdr_execution(id, provider) && admission(id, record) == Some(result)
    };
    let previous = with_pass(store, |pass| pass.quiet.remove(&codex));
    if !force
        && let Some(q) = previous
        && q.node == node
        && q.root == root
        && std::ptr::eq(q.endpoints, endpoints)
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
    let hosts: Vec<_> = hosts.iter().map(|host| host.as_str()).collect();
    let rows = match runtime.block_on(list_local_rows_pg(
        pool,
        &node,
        &hosts,
        &["pending", "bound", "retired"],
    )) {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "herdr reconnect: rows unreadable");
            return;
        }
    };
    let settled = resolve_unplaced_rows(&runtime, shared, pool, &node, codex);
    // Pruning drops old Bound observations once their rows are Retired.
    let incomplete: BTreeSet<_> = rows
        .iter()
        .filter(|row| root_replaced::incomplete_for(row))
        .map(HostedObservation::session_id)
        .collect();
    root_replaced::prune(&rows);
    let before = with_pass(store, |pass| pass.results.clone());
    let mut after = BTreeMap::new();
    let runtimes = shared
        .health_registry()
        .map(|registry| runtime.block_on(registry.all_shared_for_provider(provider)))
        .unwrap_or_default();
    let mut completed = BTreeMap::new();
    let mut complete = |record: &HostedExecution, actor: &Arc<SharedData>| {
        if let (Some(provider), Ok(channel)) = (
            ProviderKind::from_str(&record.owner.provider),
            record.owner.channel_id.parse::<u64>(),
        ) {
            completed.insert(channel, (provider, actor.clone()));
        }
    };
    for row in rows.iter().filter(|row| codex_row(&row.record) == codex) {
        let record = match &row.record {
            HostedRecord::Known(record) => record,
            _ => {
                let unknown = RowResult {
                    read_by_codex: codex,
                    nonce: String::new(),
                    reconnect: Reconnect::Unknown,
                    candidate: None,
                };
                after.insert(row.session_id(), unknown);
                continue;
            }
        };
        if record.owner.provider != provider.as_str() {
            continue;
        }
        let nonce = record.execution_nonce.clone();
        let seen = before
            .get(&row.session_id())
            .filter(|seen| seen.nonce == nonce);
        let fresh = |(reconnect, candidate)| RowResult {
            read_by_codex: codex,
            nonce: nonce.clone(),
            reconnect,
            candidate,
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
            after.insert(row.session_id(), fresh((Reconnect::Unknown, None)));
            continue;
        };
        if record.external().is_some() && record.state == HostedState::Retired {
            continue;
        }
        if record.state == HostedState::Retired {
            if runtime.block_on(root_replaced::recover_retired(actor, pool, row, None))
                == Recovery::Retired
            {
                if incomplete.contains(&row.session_id()) {
                    complete(record, actor);
                }
            } else {
                after.insert(row.session_id(), fresh((Reconnect::Withheld, None)));
            }
            continue;
        }
        let result = if let Some(candidate) = root_replaced::candidate_for(row) {
            fresh((Reconnect::RootReplaced, Some(candidate)))
        } else if let Some(seen) = seen.filter(|seen| {
            seen.reconnect == Reconnect::Refused
                || (record.state == HostedState::Bound
                    && record.owner.channel_id.parse::<u64>().is_ok_and(|channel| {
                        match seen.reconnect {
                            Reconnect::Published | Reconnect::AwaitingOwnClear => {
                                reusable(channel, record, seen.reconnect)
                            }
                            Reconnect::OutsideScope if channel != 0 => {
                                !route_unknown(channel)
                                    && !RestartScope::new(actor, ChannelId::new(channel))
                                        .matches(record)
                            }
                            _ => false,
                        }
                    }))
                || seen
                    .candidate
                    .as_ref()
                    .is_some_and(|candidate| candidate.matches(row))
        }) {
            seen.clone()
        } else {
            fresh(reconnect_unless_pending(&runtime, pool, record, actor, row))
        };
        if result.reconnect == Reconnect::Retired {
            complete(record, actor);
            continue;
        }
        if let Some(candidate) = &result.candidate
            && runtime.block_on(root_replaced::recover(actor, pool, candidate, None))
                == Recovery::Retired
        {
            complete(record, actor);
            continue;
        }
        if matches!(
            result.reconnect,
            Reconnect::Published | Reconnect::AwaitingOwnClear
        ) && let Ok(id) = record.owner.channel_id.parse()
            && let Some(route) = thread_host::reattach_route(id)
        {
            quiet
                .admitted
                .push((id, (**record).clone(), route, result.reconnect));
        }
        after.insert(row.session_id(), result);
    }
    let settled = settled && after.len() == quiet.admitted.len();
    with_pass(store, |pass| {
        if settled {
            pass.quiet.insert(codex, quiet);
        }
        // The other pass's rows keep their results; a row gone from the listing is dropped.
        let listed = |id: &i64| rows.iter().any(|row| row.session_id() == *id);
        pass.results
            .retain(|id, result| result.read_by_codex != codex && listed(id));
        pass.results.extend(after);
    });
    for (channel, (provider, shared)) in completed {
        // The retired recovery ends a front's wait held on it, so the kickoff starts that front.
        if provider == shared.provider {
            let mailbox = shared.mailbox(crate::services::discord::ChannelId::new(channel));
            let released = mailbox.v2_request(|slot| match slot.as_mut() {
                Some(owner) => owner.release_root_recovery_wait(),
                None => Ok(false),
            });
            if let Err(error) = runtime.block_on(released) {
                tracing::warn!(channel, %error, "root recovery wait not released");
            }
        }
        crate::services::discord::schedule_deferred_idle_queue_kickoff_immediate(
            shared.clone(),
            provider,
            crate::services::discord::ChannelId::new(channel),
            "herdr_root_replaced",
        );
    }
}

/// Resolves this bot's Pending rows of the pass's provider whose launch recorded no pane, each
/// nonce once in a while; it never launches. A busy channel waits for a later pass.
fn resolve_unplaced_rows(
    runtime: &Handle,
    shared: &std::sync::Arc<crate::services::discord::SharedData>,
    pool: &PgPool,
    node: &str,
    codex: bool,
) -> bool {
    use crate::services::herdr_launch::unplaced::{Unplaced, quiet, resolve_unplaced};
    let rows = match runtime.block_on(list_local_unplaced_pending_pg(pool, node)) {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "herdr unplaced: rows unreadable");
            return false;
        }
    };
    let root = crate::config::runtime_root().map(|root| root.display().to_string());
    for row in rows.iter().filter(|row| codex_row(&row.record) == codex) {
        let HostedRecord::Known(record) = &row.record else {
            continue;
        };
        let owner = &record.owner;
        let channel = owner
            .channel_id
            .parse::<u64>()
            .ok()
            .filter(|channel| *channel != 0);
        let endpoint = channel
            .and_then(thread_host::reattach_route)
            .filter(|_| record.launch.is_none())
            .map(|route| route.endpoint);
        let (Some(channel), Some(endpoint)) = (channel, endpoint) else {
            continue;
        };
        let nonce = record.execution_nonce.as_str();
        if owner.discord_token_hash != shared.token_hash
            || root.as_deref() != Some(owner.runtime_root.as_str())
            || !unplaced_due(nonce)
        {
            continue;
        }
        let Some(host) = crate::services::claude::herdr_turn::boot_launch_host() else {
            return false;
        };
        let channel = crate::services::discord::ChannelId::new(channel);
        let Ok(lease) = crate::services::discord::session_transition::UnplacedLease::try_acquire(
            shared.as_ref(),
            channel,
        ) else {
            continue;
        };
        let target = Unplaced {
            pool,
            owner,
            nonce,
            endpoint: &crate::services::turn_host::launch_endpoint(endpoint),
            host,
            quiet: quiet(),
            close_unrecorded: crate::services::discord::HERDR_OWNER_PORT.close_unrecorded,
        };
        runtime.block_on(resolve_unplaced(&lease, &target));
    }
    !rows.iter().any(|row| codex_row(&row.record) == codex)
}

/// Whether `nonce` was not tried in the last half minute; trying it now records the time.
fn unplaced_due(nonce: &str) -> bool {
    static TRIED: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
    > = std::sync::LazyLock::new(Default::default);
    let mut tried = TRIED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = std::time::Instant::now();
    tried.retain(|_, at| now.duration_since(*at) < UNPLACED_RETRY * 4);
    match tried.get(nonce) {
        Some(at) if now.duration_since(*at) < UNPLACED_RETRY => false,
        _ => {
            tried.insert(nonce.to_owned(), now);
            true
        }
    }
}

const UNPLACED_RETRY: std::time::Duration = std::time::Duration::from_secs(30);

/// A Pending execution is left to its next turn: nothing is launched or attached for it here.
pub fn reconnect_unless_pending(
    runtime: &Handle,
    pool: &PgPool,
    record: &HostedExecution,
    shared: &std::sync::Arc<crate::services::discord::SharedData>,
    row: &HostedObservation,
) -> (Reconnect, Option<RootReplacedCandidate>) {
    if record.state == HostedState::Pending {
        use crate::services::claude::herdr_turn::load;
        use crate::services::tui_prompt_dedupe as dedupe;
        let logical = &record.owner.logical_key;
        if record.owner.provider == "codex"
            && record.location.is_some()
            && let Ok(channel) = record.owner.channel_id.parse::<u64>()
            && channel != 0
            && !dedupe::herdr_execution_listed(logical)
            && let Ok(Some(event)) = dedupe::binding_events::latest_logged_read(channel, logical)
            && matches!(
                event.new,
                dedupe::binding_events::BindingTarget::Pending { .. }
            )
            && matches!(runtime.block_on(load(pool, &record.owner)), HostedLookup::Found(current) if current == *row)
        {
            let order = dedupe::herdr_listing_order(logical);
            if let Ok(_listed) = order.try_lock() {
                crate::services::session_host::try_with_tmux_source_authority(
                    logical,
                    |authority| {
                        dedupe::restore_pending_codex_herdr_source(
                            authority,
                            channel,
                            &record.execution_nonce,
                        );
                    },
                );
            }
        }
        return (Reconnect::Pending, None);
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
            route: thread_host::reattach_route(channel.get()),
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
                .is_some_and(|at| at.is_at(endpoint))
    }

    async fn publish(
        &self,
        pool: &PgPool,
        row: &HostedObservation,
        record: &HostedExecution,
        ready: Reconnect,
    ) -> bool {
        root_replaced::current(pool, row).await.is_ok()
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

pub(in crate::services::discord) fn admission(
    channel: u64,
    record: &HostedExecution,
) -> Option<Reconnect> {
    let logical = &record.owner.logical_key;
    let nonce = &record.execution_nonce;
    if admitted_herdr_source_at(channel, logical, nonce) {
        return Some(Reconnect::Published);
    }
    if record.owner.provider != "claude" {
        return None;
    }
    let order = crate::services::tui_prompt_dedupe::herdr_listing_order(logical);
    let listed = order
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let cleared = crate::services::session_host::with_tmux_source_authority(logical, |_| {
        herdr_listing(logical).is_some_and(|(current, yes)| yes && current == *nonce)
            && !crate::services::session_host::execution_closing(nonce)
            && crate::services::claude::herdr_turn::awaited_clear(channel, logical, nonce).is_some()
    });
    drop(listed);
    cleared.then_some(Reconnect::AwaitingOwnClear)
}

struct RestartReader<'a> {
    reader: &'a (dyn HerdrExecutionReader + Send + Sync),
    scope: &'a RestartScope<'a>,
    record: &'a HostedExecution,
}

impl HerdrExecutionReader for RestartReader<'_> {
    fn endpoint(&self) -> Option<&HerdrEndpointId> {
        self.reader.endpoint()
    }

    fn read_pane(&self, pane: &str) -> HerdrPaneReading {
        self.reader.read_pane(pane)
    }

    fn read_pane_with_peer(&self, pane: &str) -> (HerdrPaneReading, Option<ServerWitness>) {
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
) -> (Reconnect, Option<RootReplacedCandidate>) {
    let settle_old = requested.is_none();
    let Ok(id) = record.owner.channel_id.parse::<u64>() else {
        return (Reconnect::Unknown, None);
    };
    if id == 0 {
        return (Reconnect::Unknown, None);
    }
    let channel = ChannelId::new(id);
    let scope = RestartScope::new(shared, channel);
    if !owns_restart_row(shared, record) {
        return (Reconnect::Refused, None);
    }
    if !settle_old && !scope.matches(record) {
        return (Reconnect::of(&HerdrSourceAttach::OutsideScope, id), None);
    }
    let transition = match requested.as_ref() {
        Some(held) => SessionTransitionLease::borrow(shared.as_ref(), channel, held),
        None => SessionTransitionLease::try_acquire(shared.as_ref(), channel),
    };
    let Ok(transition) = transition else {
        return (Reconnect::Withheld, None);
    };
    let already_admitted = scope.ready(record);
    let (result, candidate) = if let Some(ready) = already_admitted {
        (ready, None)
    } else {
        if root_replaced::current(pool, row).await.is_err() {
            return (Reconnect::Withheld, None);
        }
        #[cfg(any(test, feature = "test-support"))]
        ATTACHES.with(|attaches| attaches.set(attaches.get() + 1));
        let read = registry::reader_of(record);
        let reader = RestartReader {
            reader: read.as_deref().unwrap_or(&NoHerdrEndpoint),
            scope: &scope,
            record,
        };
        let attached =
            (shared.router_ports.attach_restarted_herdr_source)(pool, row, id, &reader).await;
        if settle_old && matches!(attached, HerdrSourceAttach::Refused(HostReconcile::Missing)) {
            return match registry::retire(pool, row, Scope::Missing).await {
                Ok(_) => (Reconnect::Retired, None),
                Err(error) => {
                    tracing::warn!(?error, "missing hosted execution could not be retired");
                    (Reconnect::Withheld, None)
                }
            };
        }
        if settle_old
            && let Some(candidate) =
                missing_marker::MissingMarkerCandidate::from_refusal(row, &attached)
            && missing_marker::recover(shared, pool, &candidate, &transition).await
                == Recovery::Retired
        {
            return (Reconnect::Retired, None);
        }
        let result = Reconnect::of(&attached, id);
        if !matches!(result, Reconnect::Published | Reconnect::AwaitingOwnClear) {
            tracing::info!(channel_id = id, provider = %record.owner.provider, ?attached, "herdr reconnect after restart");
        }
        (
            result,
            settle_old
                .then(|| RootReplacedCandidate::from_refusal(row, &attached))
                .flatten(),
        )
    };
    let ready = matches!(result, Reconnect::Published | Reconnect::AwaitingOwnClear);
    let wake = settle_old
        && ready
        && (already_admitted.is_none() || !has_herdr_execution(id, &shared.provider));
    if ready && !scope.publish(pool, row, record, result).await {
        if already_admitted.is_none() {
            crate::services::tui_prompt_dedupe::rollback_herdr_reconnect(
                &record.owner.logical_key,
                &record.execution_nonce,
                id,
            );
        }
        return (Reconnect::Withheld, None);
    }
    drop(transition);
    drop(requested);
    if result == Reconnect::Published && already_admitted.is_none() {
        tracing::info!(channel_id = id, provider = %record.owner.provider, reason = "live_reconnected", "herdr reconnect after restart");
    }
    if wake && scope.ready(record) == Some(result) {
        wake_first_input(shared, channel).await;
    }
    (result, candidate)
}

async fn wake_first_input(shared: &Arc<SharedData>, channel: ChannelId) {
    use crate::services::discord::queue_io::input_owner::closed::{
        closed, owned, wake_waiting_owner,
    };
    if shared.mailbox_peek(channel).is_none() {
        return;
    }
    if owned(shared, channel).await {
        wake_waiting_owner(shared, channel).await;
    } else {
        closed(shared, &shared.provider, channel, "herdr_reattached");
    }
}

pub async fn first_input_waits(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> bool {
    first_input_waits_with_transition(shared, provider, channel, None).await
}

pub(in crate::services::discord) async fn first_input_waits_with_transition(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    transition: Option<&Arc<OwnedMutexGuard<()>>>,
) -> bool {
    first_input_hold(shared, provider, channel, transition)
        .await
        .is_some()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirstInputHold {
    Reconnect,
    SourceUnproven,
}

pub async fn first_input_hold(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    transition: Option<&Arc<OwnedMutexGuard<()>>>,
) -> Option<FirstInputHold> {
    let pool = shared.pg_pool.as_ref()?;
    let scope = RestartScope::new(shared, channel);
    if provider != &shared.provider
        || match &scope.route {
            Some(route) => {
                crate::config::session_hosts::local_node().as_deref()
                    != Some(route.endpoint.execution_node.as_str())
            }
            None => !route_unknown(channel.get()),
        }
    {
        return None;
    }
    let channel_text = channel.to_string();
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: &shared.token_hash,
        channel_id: &channel_text,
    };
    let row = match load_hosted_execution_pg(
        pool,
        HostedLookupKey::Canonical {
            provider: provider.as_str(),
            identity,
        },
    )
    .await
    {
        HostedLookup::Found(row) => row,
        HostedLookup::Missing => return None,
        HostedLookup::Unknown(_) | HostedLookup::Conflict(_) => {
            return Some(FirstInputHold::Reconnect);
        }
    };
    let record = match &row.record {
        HostedRecord::Known(record) if record.state == HostedState::Bound => record,
        HostedRecord::Legacy | HostedRecord::Known(_) => return None,
        HostedRecord::Unknown(_) => return Some(FirstInputHold::Reconnect),
    };
    if record.owner.provider != provider.as_str()
        || record.owner.channel_id != channel_text
        || !owns_restart_row(shared, record)
    {
        return None;
    }
    if scope.route.is_none() {
        return Some(FirstInputHold::Reconnect);
    }
    if !scope.matches(record) {
        return None;
    }
    if !scope.route_current() {
        return route_unknown(channel.get()).then_some(FirstInputHold::Reconnect);
    }
    let free = || shared.transition_locks().lock(channel).try_lock_owned();
    let held = transition.cloned().or_else(|| free().ok().map(Arc::new));
    let Some(held) = held else {
        let Ok(held) = shared.transition_locks().acquire(channel).await else {
            return Some(FirstInputHold::Reconnect);
        };
        let held = Arc::new(held);
        return Box::pin(first_input_hold(shared, provider, channel, Some(&held))).await;
    };
    if SessionTransitionLease::borrow(shared.as_ref(), channel, &held).is_err() {
        return Some(FirstInputHold::Reconnect);
    }
    if let Some(ready) = scope.ready(record) {
        return (!has_herdr_execution(channel.get(), provider)
            && !scope.publish(pool, &row, record, ready).await)
            .then_some(FirstInputHold::Reconnect);
    }
    let shared = shared.clone();
    let pool = pool.clone();
    let runtime = Handle::current();
    let result = tokio::task::spawn_blocking(move || {
        let HostedRecord::Known(record) = &row.record else {
            return Reconnect::Unknown;
        };
        runtime
            .block_on(reconnect_row(&shared, &pool, record, &row, Some(held)))
            .0
    })
    .await;
    match result {
        Ok(Reconnect::SourceUnproven) => Some(FirstInputHold::SourceUnproven),
        Ok(Reconnect::Withheld | Reconnect::Unknown | Reconnect::OutsideScope) | Err(_) => {
            Some(FirstInputHold::Reconnect)
        }
        Ok(_) => None,
    }
}

/// The latest pass's counts: rows read, then published, refused or withheld, unknown and pending.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct ReconnectCounts {
    pub channels: usize,
    pub published: usize,
    pub withheld: usize,
    pub unknown: usize,
    pub pending: usize,
}

/// The input holds the latest pass counted, `None` before any pass.
type HeldInputs = Option<Result<usize, String>>;

/// A node with a local endpoint: the latest pass's counts and held inputs, without file reads.
/// `None` without one.
pub fn local_reconnect_health() -> Option<(ReconnectCounts, HeldInputs)> {
    if registry::local_hosts(true).is_empty() {
        return None;
    }
    Some(with_pass(&pass_store(), |pass| {
        (counts_for(pass), pass.holds.clone())
    }))
}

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
            | Reconnect::SourceUnproven
            | Reconnect::RootReplaced => counts.withheld += 1,
            Reconnect::Unknown => counts.unknown += 1,
            Reconnect::Pending => counts.pending += 1,
        }
    }
    counts
}
