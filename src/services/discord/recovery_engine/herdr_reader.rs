//! The restart pass over this node's Herdr rows. Every pane reading goes through the session host's
//! recover port on one server; nothing here writes a pane.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use sqlx::PgPool;
use tokio::runtime::Handle;

use super::herdr_attach::HerdrSourceAttach;
use super::herdr_server_replaced::canonical_row;
use super::host_reconcile::{HostReconcile, reconcile_hosted};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLookup, HostedObservation, HostedRecord, HostedState,
    list_local_herdr_rows_pg, list_local_unplaced_pending_pg,
};
use crate::services::discord::herdr_terminate::root_replaced::{
    self, Recovery, RootReplacedCandidate, missing_marker,
};
use crate::services::discord::session_runtime::resolve_thread_parent_and_record;
use crate::services::discord::{ChannelId, SharedData, queue_io::input_owner::restart_gate};
use crate::services::provider::ProviderKind;
use crate::services::session_host::{
    HerdrExecutionMatch, NoHerdrEndpoint, SocketHerdrReader, herdr_endpoints,
    surface_policy::{Relation, relation},
    thread_host,
};
use crate::services::tui_prompt_dedupe::herdr_execution_listed;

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
    /// The source was restored, or the execution's own clear admits input.
    Published,
    /// Refused on what was read; tried again only for a new execution.
    Refused,
    /// Refused for now; read again on the next pass.
    Withheld,
    Unknown,
    /// Left to its next turn; nothing is launched or attached here.
    Pending,
    RootReplaced,
    Retired,
}

impl Reconnect {
    fn of(attach: &HerdrSourceAttach) -> Self {
        use HerdrExecutionMatch::{Mismatch, Unknown};
        match attach {
            HerdrSourceAttach::Published { .. } | HerdrSourceAttach::AwaitingClear => {
                Self::Published
            }
            HerdrSourceAttach::Refused(HostReconcile::Herdr(Mismatch(
                crate::services::session_host::HerdrMismatch::RootReplaced,
            ))) => Self::RootReplaced,
            HerdrSourceAttach::Refused(HostReconcile::Herdr(Mismatch(_)))
            | HerdrSourceAttach::Refused(HostReconcile::Missing) => Self::Refused,
            HerdrSourceAttach::Refused(HostReconcile::Herdr(Unknown(_)))
            | HerdrSourceAttach::Refused(HostReconcile::Unresolved(_)) => Self::Unknown,
            _ => Self::Withheld,
        }
    }

    fn settled(self) -> bool {
        matches!(self, Self::Published | Self::Refused)
    }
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
struct Pass {
    results: Results,
    holds: Option<Result<usize, String>>,
}

const NO_PASS: Pass = Pass {
    results: BTreeMap::new(),
    holds: None,
};

#[cfg(not(any(test, feature = "test-support")))]
static RECONNECTS: Mutex<Pass> = Mutex::new(NO_PASS);

#[cfg(not(any(test, feature = "test-support")))]
fn with_pass<R>(use_it: impl FnOnce(&mut Pass) -> R) -> R {
    use_it(&mut RECONNECTS.lock().unwrap_or_else(PoisonError::into_inner))
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Tests see only the passes run on their own thread.
    static RECONNECTS: std::cell::RefCell<Pass> = const { std::cell::RefCell::new(NO_PASS) };
    /// Passes on this thread that got past the endpoint switch.
    pub static PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Restart attaches this thread's passes ran.
    pub static ATTACHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-support"))]
fn with_pass<R>(use_it: impl FnOnce(&mut Pass) -> R) -> R {
    RECONNECTS.with_borrow_mut(use_it)
}

/// Whether a Codex pass reads `row`; every other row, an unreadable one included, is the
/// Claude pass's.
fn codex_row(row: &HostedRecord) -> bool {
    matches!(row, HostedRecord::Known(record) if record.owner.provider == "codex")
}

/// After a restart, reconnects this node's Bound Herdr rows of `provider`'s pass; a settled one is
/// not read again. Without a local endpoint, or in the Codex pass off Herdr, it reads nothing.
pub fn reconnect_restarted_herdr_with_shared(shared: &Arc<SharedData>, provider: &ProviderKind) {
    reconnect_pass(shared, provider, false);
}

pub fn reconnect_at_boot(shared: &Arc<SharedData>) -> bool {
    reconnect_pass(shared, &shared.provider, true)
}

enum ReplayChannel {
    Child(u64),
    AwaitParent(u64),
}

fn replay_channel(
    runtime: &Handle,
    shared: &SharedData,
    row: &HostedObservation,
    boot: bool,
) -> Option<ReplayChannel> {
    let HostedRecord::Known(record) = &row.record else {
        return None;
    };
    let owner = &record.owner;
    if owner.provider != shared.provider.as_str() || owner.discord_token_hash != shared.token_hash {
        return None;
    }
    let channel = owner.channel_id.parse::<u64>().ok().filter(|id| *id != 0)?;
    if crate::services::turn_host::expected_owner(&shared.provider, channel, row.session_key())
        .as_ref()
        != Some(owner)
        || matches!(thread_host::recovery_policy(channel), (Some(_), false))
    {
        return None;
    }
    let prior = relation(channel);
    if !matches!(prior, Relation::Child { .. })
        && (boot || prior == Relation::Unresolved)
        && let Some(http) = shared.serenity_http_or_token_fallback()
    {
        let id = ChannelId::new(channel);
        let _ = runtime.block_on(resolve_thread_parent_and_record(&http, id));
    }
    if relation(channel) == Relation::Unresolved {
        return Some(ReplayChannel::AwaitParent(channel));
    }
    thread_host::checked_child_endpoint(channel, row)?;
    if record.state == HostedState::Pending {
        if owner.provider != "claude" || (record.location.is_some() && record.expected.is_none()) {
            return None;
        }
        crate::services::herdr_launch::unplaced::launch_context(
            owner,
            &record.execution_nonce,
            Some(channel),
        )
        .ok()?;
    }
    Some(ReplayChannel::Child(channel))
}

fn reconnect_pass(shared: &Arc<SharedData>, provider: &ProviderKind, boot: bool) -> bool {
    let codex = *provider == ProviderKind::Codex;
    if codex && !crate::services::turn_host::herdr_turn_switched_on_for(provider) {
        return true;
    }
    if herdr_endpoints().is_empty() {
        return true;
    }
    #[cfg(any(test, feature = "test-support"))]
    PASSES.with(|passes| passes.set(passes.get() + 1));
    // Counted here, off the async runtime, so a health request reads no hold files.
    let holds = crate::services::claude::herdr_turn::input_holds().map(|holds| holds.len());
    with_pass(|pass| pass.holds = Some(holds));
    // A hold left by the previous process may wait with no input to run its pass.
    crate::services::claude::herdr_turn::warn_long_in_flight_holds();
    let (Some(pool), Some(node), Ok(runtime)) = (
        shared.pg_pool.as_ref(),
        crate::config::session_hosts::local_node(),
        Handle::try_current(),
    ) else {
        return true;
    };
    let Some(mut held) = resolve_unplaced_rows(&runtime, shared, pool, &node, codex, boot) else {
        return false;
    };
    let rows = match runtime.block_on(list_local_herdr_rows_pg(
        pool,
        &node,
        &["pending", "bound", "retired"],
    )) {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "herdr reconnect: rows unreadable");
            return false;
        }
    };
    // Pruning drops old Bound observations once their rows are Retired.
    let incomplete: BTreeSet<_> = rows
        .iter()
        .filter(|row| root_replaced::incomplete_for(row))
        .map(HostedObservation::session_id)
        .collect();
    root_replaced::prune(&rows);
    let before = with_pass(|pass| pass.results.clone());
    let mut after = BTreeMap::new();
    let mut completed = BTreeMap::new();
    let mut complete = |record: &HostedExecution| {
        if let (Some(provider), Ok(channel)) = (
            ProviderKind::from_str(&record.owner.provider),
            record.owner.channel_id.parse::<u64>(),
        ) {
            completed.insert(channel, provider);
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
        let replay = replay_channel(&runtime, shared, row, boot);
        if record.state == HostedState::Retired {
            if boot {
                continue;
            }
            if runtime.block_on(root_replaced::recover_retired(shared, pool, row, None))
                == Recovery::Retired
            {
                if incomplete.contains(&row.session_id()) {
                    complete(record);
                }
            } else {
                after.insert(row.session_id(), fresh((Reconnect::Withheld, None)));
            }
            continue;
        }
        let child = match replay {
            Some(ReplayChannel::Child(channel)) => {
                held.insert(channel);
                Some(channel)
            }
            Some(ReplayChannel::AwaitParent(channel)) => {
                held.insert(channel);
                continue;
            }
            None if boot => continue,
            None => None,
        };
        let bound = !boot && record.state == HostedState::Bound;
        let seen = seen.filter(|_| child.is_none_or(|id| bound && thread_host::runs_herdr(id)));
        let result = if let Some(candidate) = root_replaced::candidate_for(row) {
            fresh((Reconnect::RootReplaced, Some(candidate)))
        } else if let Some(seen) = seen.filter(|seen| {
            seen.candidate
                .as_ref()
                .is_some_and(|candidate| candidate.matches(row))
        }) {
            seen.clone()
        } else {
            match seen {
                Some(seen) if seen.reconnect.settled() => seen.clone(),
                // Only this pass's own refusal listed the pane; any other listing is this process's.
                _ if child.is_none()
                    && seen.is_none_or(|s| s.reconnect == Reconnect::Pending)
                    && herdr_execution_listed(&record.owner.logical_key) =>
                {
                    continue;
                }
                _ => fresh(reconnect_unless_pending(
                    &runtime, pool, record, shared, row,
                )),
            }
        };
        if let Some(channel) = child
            && matches!(
                result.reconnect,
                Reconnect::Published | Reconnect::Retired | Reconnect::Refused
            )
        {
            held.remove(&channel);
        }
        if result.reconnect == Reconnect::Retired {
            continue;
        }
        if let Some(candidate) = &result.candidate
            && runtime.block_on(root_replaced::recover(shared, pool, candidate, None))
                == Recovery::Retired
        {
            complete(record);
            continue;
        }
        after.insert(row.session_id(), result);
    }
    with_pass(|pass| {
        // The other pass's rows keep their results; a row gone from the listing is dropped.
        let listed = |id: &i64| rows.iter().any(|row| row.session_id() == *id);
        pass.results
            .retain(|id, result| result.read_by_codex != codex && listed(id));
        pass.results.extend(after);
    });
    if boot {
        for &channel in &held {
            thread_host::record_judged(channel, None);
        }
    }
    if *provider == shared.provider {
        restart_gate::update_replay(shared, boot, &held);
    }
    for (channel, provider) in completed {
        // The retired recovery ends a front's wait held on it, so the kickoff starts that front.
        if provider == shared.provider {
            let mailbox = shared.mailbox(ChannelId::new(channel));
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
            ChannelId::new(channel),
            "herdr_root_replaced",
        );
    }
    true
}

/// Resolves this bot's Pending rows of the pass's provider whose launch recorded no pane, each
/// nonce once in a while; it never launches. A busy channel waits for a later pass.
fn resolve_unplaced_rows(
    runtime: &Handle,
    shared: &Arc<SharedData>,
    pool: &PgPool,
    node: &str,
    codex: bool,
    boot: bool,
) -> Option<BTreeSet<u64>> {
    use crate::services::herdr_launch::unplaced::{Resolution, Unplaced, quiet, resolve_unplaced};
    let mut held = BTreeSet::new();
    let rows = match runtime.block_on(list_local_unplaced_pending_pg(pool, node)) {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "herdr unplaced: rows unreadable");
            return None;
        }
    };
    let root = crate::config::runtime_root().map(|root| root.display().to_string());
    for row in rows.iter().filter(|row| codex_row(&row.record) == codex) {
        let HostedRecord::Known(record) = &row.record else {
            continue;
        };
        let owner = &record.owner;
        let channel = owner.channel_id.parse::<u64>().ok().filter(|id| *id != 0);
        match replay_channel(runtime, shared, row, boot) {
            Some(ReplayChannel::Child(channel)) => {
                held.insert(channel);
            }
            Some(ReplayChannel::AwaitParent(channel)) => {
                held.insert(channel);
                continue;
            }
            None if boot || channel.is_some_and(|id| thread_host::recovery_policy(id).1) => {
                continue;
            }
            None => {}
        }
        let endpoint = channel.and_then(|id| thread_host::recovery_policy(id).0);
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
            continue;
        };
        let channel = ChannelId::new(channel);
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
        if runtime.block_on(resolve_unplaced(&lease, &target)) == Resolution::Retired {
            held.remove(&channel.get());
        }
    }
    Some(held)
}

/// Whether `nonce` was not tried in the last half minute; trying it now records the time.
fn unplaced_due(nonce: &str) -> bool {
    static TRIED: std::sync::LazyLock<
        Mutex<std::collections::HashMap<String, std::time::Instant>>,
    > = std::sync::LazyLock::new(Default::default);
    let mut tried = TRIED.lock().unwrap_or_else(PoisonError::into_inner);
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

fn pending_source(record: &HostedExecution, channel: u64) -> Option<()> {
    use crate::services::tui_prompt_dedupe::{
        binding_context,
        binding_events::{self, BindingTarget},
        hosted_source,
    };
    let owner = &record.owner;
    let nonce = &record.execution_nonce;
    let context = binding_context::execution_context(&owner.provider, nonce).ok()?;
    let pin = hosted_source::capture_session_in_context(
        &context,
        context.expected_native_session_id.as_deref()?,
    )?;
    if pin.channel_id != channel || pin.logical_key != owner.logical_key {
        return None;
    }
    let history = binding_events::records_strict(channel).ok()?.ok()?;
    let event = history.into_iter().rfind(|e| {
        e.tmux_session == owner.logical_key && !matches!(e.new, BindingTarget::Rejected { .. })
    })?;
    let exact = event.execution_nonce.as_ref() == Some(nonce) && event.provider == owner.provider;
    use BindingTarget::{Resolved, Source};
    (exact && matches!(event.new, Source(s) | Resolved { source: s, .. } if s == pin.source))
        .then_some(())
}

async fn retire_missing(
    pool: &PgPool,
    row: &HostedObservation,
) -> (Reconnect, Option<RootReplacedCandidate>) {
    use crate::services::herdr_launch::retire::{self, Scope};
    match retire::observed(pool, row, Scope::Missing).await {
        Ok(_) => (Reconnect::Retired, None),
        Err(error) => {
            tracing::warn!(?error, "missing herdr execution could not be retired");
            (Reconnect::Withheld, None)
        }
    }
}

pub fn reconnect_unless_pending(
    runtime: &Handle,
    pool: &PgPool,
    record: &HostedExecution,
    shared: &Arc<SharedData>,
    row: &HostedObservation,
) -> (Reconnect, Option<RootReplacedCandidate>) {
    runtime.block_on(async {
        let parsed = record.owner.channel_id.parse::<u64>().ok();
        let Some(channel) = parsed.filter(|id| *id != 0) else {
            return (Reconnect::Unknown, None);
        };
        let child = thread_host::recovery_policy(channel).1;
        if record.state == HostedState::Pending && (!child || record.owner.provider != "claude") {
            return (Reconnect::Pending, None);
        }
        use crate::services::discord::session_transition::SessionTransitionLease;
        let id = ChannelId::new(channel);
        let Ok(_transition) = SessionTransitionLease::try_acquire(shared.as_ref(), id) else {
            return (Reconnect::Withheld, None);
        };
        if root_replaced::current(pool, row).await.is_err() {
            return (Reconnect::Withheld, None);
        }
        let canonical = || canonical_row(pool, &shared.token_hash, &shared.provider, id);
        let bound;
        let (row, record) = if child {
            use crate::db::dispatched_sessions::hosted_execution::{HostedCasOutcome, bind_pg};
            let Some(current) = canonical().await.filter(|now| {
                now == row && thread_host::checked_child_endpoint(channel, now).is_some()
            }) else {
                return (Reconnect::Withheld, None);
            };
            if record.state == HostedState::Pending {
                if crate::services::session_host::execution_closing(&record.execution_nonce) {
                    return (Reconnect::Pending, None);
                }
                if record.expected.is_none() {
                    return retire_missing(pool, &current).await;
                }
                let Some(reader) = SocketHerdrReader::of(record) else {
                    return (Reconnect::Pending, None);
                };
                match reconcile_hosted(&HostedLookup::Found(current.clone()), &reader) {
                    HostReconcile::Missing => return retire_missing(pool, &current).await,
                    HostReconcile::Pending(HerdrExecutionMatch::Mismatch(_)) => {
                        return (Reconnect::Refused, None);
                    }
                    HostReconcile::Pending(HerdrExecutionMatch::Match) => {}
                    _ => return (Reconnect::Pending, None),
                }
                if pending_source(record, channel).is_none()
                    || bind_pg(pool, &current, &record.owner, &record.execution_nonce).await
                        != Ok(HostedCasOutcome::Written)
                {
                    return (Reconnect::Pending, None);
                }
                let mut expected = record.clone();
                expected.state = HostedState::Bound;
                let Some(now) = canonical().await.filter(|now| {
                    now.session_id() == row.session_id()
                        && matches!(&now.record, HostedRecord::Known(r) if r == &expected)
                }) else {
                    return (Reconnect::Withheld, None);
                };
                bound = now;
            } else {
                bound = current;
            }
            let HostedRecord::Known(live) = &bound.record else {
                return (Reconnect::Withheld, None);
            };
            (&bound, live)
        } else {
            (row, record)
        };
        #[cfg(any(test, feature = "test-support"))]
        ATTACHES.with(|attaches| attaches.set(attaches.get() + 1));
        let attached = reconnect(shared, pool, record).await;
        if child
            && Reconnect::of(&attached) == Reconnect::Published
            && (matches!(attached, HerdrSourceAttach::Published { bound: false, .. })
                || root_replaced::current(pool, row).await.is_err()
                || !thread_host::seed_recovered(channel, row))
        {
            return (Reconnect::Withheld, None);
        }
        if matches!(attached, HerdrSourceAttach::Refused(HostReconcile::Missing)) {
            return retire_missing(pool, row).await;
        }
        if let Some(candidate) =
            missing_marker::MissingMarkerCandidate::from_refusal(row, &attached)
            && missing_marker::recover(shared, pool, &candidate, &_transition).await
                == Recovery::Retired
        {
            return (Reconnect::Retired, None);
        }
        (
            Reconnect::of(&attached),
            RootReplacedCandidate::from_refusal(row, &attached),
        )
    })
}

async fn reconnect(
    shared: &crate::services::discord::SharedData,
    pool: &PgPool,
    record: &HostedExecution,
) -> HerdrSourceAttach {
    let Ok(channel) = record.owner.channel_id.parse::<u64>() else {
        return HerdrSourceAttach::Refused(HostReconcile::Unresolved("channel id".into()));
    };
    let attach = shared.router_ports.attach_restarted_herdr_source;
    let attached = match SocketHerdrReader::of(record) {
        Some(reader) => attach(pool, &record.owner, channel, &reader).await,
        None => attach(pool, &record.owner, channel, &NoHerdrEndpoint).await,
    };
    if matches!(attached, HerdrSourceAttach::Published { bound: true, .. }) {
        tracing::info!(channel, provider = %record.owner.provider, ?attached, reason = "live_reconnected", "herdr reconnect after restart");
    } else {
        tracing::info!(channel, provider = %record.owner.provider, ?attached, "herdr reconnect after restart");
    }
    attached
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
    if herdr_endpoints().is_empty() {
        return None;
    }
    Some((reconnect_counts(), with_pass(|pass| pass.holds.clone())))
}

pub fn reconnect_counts() -> ReconnectCounts {
    let results: Vec<Reconnect> =
        with_pass(|pass| pass.results.values().map(|r| r.reconnect).collect());
    let mut counts = ReconnectCounts {
        channels: results.len(),
        ..ReconnectCounts::default()
    };
    for result in results {
        match result {
            Reconnect::Published => counts.published += 1,
            Reconnect::Retired => {}
            Reconnect::Refused | Reconnect::Withheld | Reconnect::RootReplaced => {
                counts.withheld += 1
            }
            Reconnect::Unknown => counts.unknown += 1,
            Reconnect::Pending => counts.pending += 1,
        }
    }
    counts
}
