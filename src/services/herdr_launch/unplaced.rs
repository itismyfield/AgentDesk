//! A Pending whose create outcome never came back, resolved under the channel's transition lease:
//! close unrecorded executions, remove the launch's untouched shell, adopt its provider or retire.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use futures::future::BoxFuture;
use sqlx::PgPool;

use super::{
    EvidenceProbe, HerdrLaunchEndpoint, HerdrLaunchHost, load_row, on_blocking_thread,
    pane_location, retire_own_pending_as, source_ref,
};
use crate::db::dispatched_sessions::hosted_execution::{
    ExpectedExecution, HostedCasOutcome, HostedExecution, HostedLocation, HostedOwner,
    HostedRecord, HostedState, ProcessStamp, record_launch_evidence_pg,
};
use crate::services::discord::session_transition::UnplacedLease;
use crate::services::session_host::{PaneOccupant, ServerWitness, herdr::contract::WriteAdmission};
use crate::services::tui_prompt_dedupe::binding_context::{
    BindingContext, context_of_env_path, execution_context,
};

/// How long after a launch's last client work, or this process's start, before it is judged.
pub const UNPLACED_QUIET: Duration = Duration::from_secs(60);
const ENDED_KEPT: Duration = Duration::from_secs(3_600);
/// Reads after one round of orphan closes and one residue removal; neither is ever repeated.
const PASSES: usize = 3;

/// Each launch this process started, and when its last client work ended (`None` while running).
static IN_FLIGHT: LazyLock<Mutex<HashMap<String, Option<Instant>>>> = LazyLock::new(Mutex::default);
static PROCESS_SEEN: LazyLock<Instant> = LazyLock::new(Instant::now);

fn in_flight() -> MutexGuard<'static, HashMap<String, Option<Instant>>> {
    IN_FLIGHT.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn launch_in_flight(nonce: &str) -> bool {
    matches!(in_flight().get(nonce), Some(None))
}

/// One launch's client work; it ends when the launch and every worker it started drop their clone.
pub(crate) struct LaunchInFlight(String);

impl LaunchInFlight {
    pub(crate) fn begin(nonce: &str) -> Arc<Self> {
        LazyLock::force(&PROCESS_SEEN);
        let mut launches = in_flight();
        launches.retain(|_, ended| ended.is_none_or(|at| at.elapsed() < ENDED_KEPT));
        launches.insert(nonce.to_owned(), None);
        Arc::new(Self(nonce.to_owned()))
    }

    pub(crate) fn nonce(&self) -> &str {
        &self.0
    }
}

impl Drop for LaunchInFlight {
    fn drop(&mut self) {
        in_flight().insert(self.0.clone(), Some(Instant::now()));
    }
}

/// Refuses a launch still running here, or one whose last work or context is too recent.
fn quiet_since(nonce: &str, created: SystemTime, quiet: Duration) -> Result<(), String> {
    let since = match in_flight().get(nonce) {
        Some(None) => return Err("launch in flight".into()),
        Some(Some(ended)) => *ended,
        None => *PROCESS_SEEN,
    };
    let created_age = created.elapsed().unwrap_or(Duration::ZERO);
    if since.elapsed() < quiet || created_age < quiet {
        return Err("launch too recent".into());
    }
    Ok(())
}

/// One pane of a workspace whose label names the channel, and what runs in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelPane {
    pub workspace_id: String,
    pub pane_id: String,
    pub label: String,
    pub token: Option<String>,
    /// Its workspace holds this pane alone in one tab.
    pub pristine: bool,
    pub occupant: PaneOccupant,
}

/// The shell a lost create left, read on `witness`'s server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Residue {
    pub parent_pane_id: Option<String>,
    pub pane_id: String,
    pub label: String,
    pub token: Option<String>,
    pub root: ProcessStamp,
    pub witness: ServerWitness,
}

enum Label<'a> {
    /// A workspace with the channel's display name and no valid launch token.
    Bare,
    Marked(&'a str),
}

fn valid_nonce(nonce: &str) -> bool {
    nonce.len() == 32
        && nonce
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn other_launch_marker(logical_key: &str, label: &str) -> bool {
    label.rsplit_once('#').is_some_and(|(owner, nonce)| {
        !owner.is_empty() && owner != logical_key && valid_nonce(nonce)
    })
}

fn label_of<'a>(logical_key: &str, label: &'a str, token: Option<&'a str>) -> Option<Label<'a>> {
    if label == logical_key {
        return Some(
            token
                .filter(|nonce| valid_nonce(nonce))
                .map_or(Label::Bare, Label::Marked),
        );
    }
    let nonce = label.strip_prefix(logical_key)?.strip_prefix('#')?;
    valid_nonce(nonce).then_some(Label::Marked(nonce))
}

/// Whether a workspace label is one a launch of `logical_key` gives; no other pane is read.
pub(crate) fn candidate_label(logical_key: &str, label: &str) -> bool {
    label_of(logical_key, label, None).is_some()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Plan {
    Held(String),
    /// Unrecorded executions of this channel, by nonce and pane.
    Orphans(Vec<(String, String)>),
    Dispose {
        pane_id: String,
        label: String,
        root: ProcessStamp,
    },
    Adopt {
        pane_id: String,
    },
    Retire,
}

/// What to do about Pending `nonce` from every pane its channel's labels hold; nothing is read.
pub(crate) fn judge(
    panes: &[ChannelPane],
    owner: &HostedOwner,
    nonce: &str,
    context_of: &dyn Fn(&Path) -> Result<Option<BindingContext>, String>,
) -> Plan {
    let held = |pane: &ChannelPane, why: &str| Plan::Held(format!("pane {}: {why}", pane.pane_id));
    let (mut own, mut orphans, mut residues) = (Vec::new(), Vec::new(), Vec::new());
    for pane in panes {
        let Some(label) = label_of(&owner.logical_key, &pane.label, pane.token.as_deref()) else {
            continue;
        };
        match &pane.occupant {
            PaneOccupant::Unreadable(why) => return held(pane, why),
            PaneOccupant::Provider { context, .. } => {
                let ctx = match context_of(context) {
                    Ok(Some(ctx)) => ctx,
                    Ok(None) => continue,
                    Err(why) => return held(pane, &why),
                };
                let channel = ctx.channel_id.map(|channel| channel.to_string());
                if ctx.provider != owner.provider
                    || channel.as_deref() != Some(owner.channel_id.as_str())
                    || ctx.tmux_session != owner.logical_key
                {
                    continue;
                }
                match label {
                    // A distinct token under the same display label can identify another launch.
                    Label::Marked(marked)
                        if pane.label == owner.logical_key
                            && marked != nonce
                            && ctx.execution_nonce != nonce => {}
                    Label::Marked(marked) if marked != ctx.execution_nonce => {
                        return held(
                            pane,
                            "the provider runs under another launch's label or token",
                        );
                    }
                    _ if ctx.execution_nonce == nonce => own.push(pane),
                    Label::Marked(_) => orphans.push((ctx.execution_nonce, pane.pane_id.clone())),
                    Label::Bare => {
                        return held(pane, "an unrecorded provider under the bare label");
                    }
                }
            }
            PaneOccupant::LoneShell { root, .. } => match label {
                Label::Marked(marked) if marked == nonce && pane.pristine => {
                    residues.push((pane, root));
                }
                Label::Marked(marked) if marked == nonce => return held(pane, "residue_touched"),
                Label::Marked(_) | Label::Bare => {}
            },
        }
    }
    if own.len() > 1 || residues.len() > 1 || (!own.is_empty() && !residues.is_empty()) {
        return Plan::Held("several panes claim the launch".into());
    }
    if !orphans.is_empty() {
        return Plan::Orphans(orphans);
    }
    if let Some((pane, root)) = residues.pop() {
        return Plan::Dispose {
            pane_id: pane.pane_id.clone(),
            label: pane.label.clone(),
            root: root.clone(),
        };
    }
    match own.pop() {
        Some(pane) => Plan::Adopt {
            pane_id: pane.pane_id.clone(),
        },
        None => Plan::Retire,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// The row now records the launch's pane and provider.
    Adopted,
    /// The row is Retired, by this resolution or an earlier one; a fresh launch may follow.
    Retired,
    Held(String),
}

/// One unplaced Pending and where its launch went.
pub struct Unplaced<'a> {
    pub pool: &'a PgPool,
    pub owner: &'a HostedOwner,
    pub nonce: &'a str,
    pub endpoint: &'a HerdrLaunchEndpoint,
    pub host: Arc<dyn HerdrLaunchHost>,
    pub quiet: Duration,
    /// Closes an orphan no row records while `holds` still reads true under its fence.
    pub close_unrecorded:
        for<'b> fn(&'b HostedExecution, BoxFuture<'b, bool>) -> BoxFuture<'b, Result<(), String>>,
}

/// Resolves the Pending while `lease` holds its channel; every write is a CAS on what was read.
pub async fn resolve_unplaced(lease: &UnplacedLease, target: &Unplaced<'_>) -> Resolution {
    resolve_leased(lease, target, None, None).await
}

pub(crate) type BorrowedLease<'a> = &'a UnplacedLease;
#[cfg(unix)]
pub(crate) type OwnedLease = UnplacedLease;

pub(crate) async fn resolve_leased(
    lease: BorrowedLease<'_>,
    target: &Unplaced<'_>,
    admission: Option<Arc<WriteAdmission>>,
    expected: Option<&HostedExecution>,
) -> Resolution {
    let resolution = if lease.covers(target.owner) {
        resolve(target, admission, expected).await
    } else {
        Resolution::Held("the lease is another channel's".into())
    };
    tracing::info!(
        event = "herdr_unplaced_pending",
        channel = %target.owner.channel_id,
        nonce = target.nonce,
        ?resolution,
    );
    resolution
}

async fn resolve(
    target: &Unplaced<'_>,
    admission: Option<Arc<WriteAdmission>>,
    expected: Option<&HostedExecution>,
) -> Resolution {
    let (owner, nonce) = (target.owner, target.nonce);
    // Callers read only this node's rows and endpoints; the row must name both and this runtime.
    let root = crate::config::runtime_root().map(|root| root.display().to_string());
    if target.endpoint.execution_node != owner.owner_node
        || root.as_deref() != Some(owner.runtime_root.as_str())
    {
        return Resolution::Held("another node's or runtime's launch".into());
    }
    let mut closed = false;
    for _ in 0..PASSES {
        match unplaced(target, expected).await {
            Ok(true) => {}
            Ok(false) => return Resolution::Retired,
            Err(why) => return Resolution::Held(why),
        }
        let context = match execution_context(&owner.provider, nonce) {
            Ok(ctx) => ctx,
            Err(why) => return Resolution::Held(why),
        };
        let child = context.thread_parent();
        if let Some(parent) = child {
            if context
                .channel_id
                .map(|channel| channel.to_string())
                .as_ref()
                != Some(&owner.channel_id)
                || context.tmux_session != owner.logical_key
                || context.owner_runtime_root != owner.runtime_root
                || super::verify_parent(owner, target.endpoint, parent).is_err()
            {
                return Resolution::Held("child launch context changed".into());
            }
        }
        let created: SystemTime = context.created_at.into();
        if let Err(why) = quiet_since(nonce, created, target.quiet) {
            return Resolution::Held(why);
        }
        let (endpoint, key) = (target.endpoint.clone(), owner.logical_key.clone());
        let owned = nonce.to_owned();
        let read = on_blocking_thread(&target.host, move |host| {
            let witness = host.unplaced_witness(&endpoint, &owned)?;
            if child.is_some() {
                let marker = super::workspace_marker(&key, &owned);
                let panes = host.child_panes(&endpoint, &marker, &witness)?;
                if !panes.is_empty() {
                    if !matches!(panes.as_slice(), [pane] if pane.label == marker) {
                        return Err("child tab identity ambiguous".into());
                    }
                    return Ok((witness, panes, child));
                }
            }
            let mut panes = host.channel_panes(&endpoint, &key, &witness)?;
            if child.is_some() {
                panes.retain(|pane| matches!(label_of(&key, &pane.label, pane.token.as_deref()), Some(Label::Marked(nonce)) if nonce == owned));
            }
            Ok::<_, String>((witness, panes, None))
        });
        let (witness, panes, tab_parent) = match read.await {
            Some(Ok(read)) => read,
            Some(Err(why)) => return Resolution::Held(why),
            None => return Resolution::Held("pane read panicked".into()),
        };
        if child.is_some_and(|parent| super::verify_parent(owner, target.endpoint, parent).is_err())
        {
            return Resolution::Held("child endpoint changed during recovery".into());
        }
        if let (Some(parent), [pane]) = (tab_parent, panes.as_slice()) {
            match super::checked(
                target.pool,
                owner,
                target.endpoint,
                &target.host,
                parent,
                &witness,
            )
            .await
            {
                Ok((super::HerdrPlacement::ParentTab { workspace_id, .. }, _))
                    if workspace_id == pane.workspace_id => {}
                _ => return Resolution::Held("child workspace unverified".into()),
            }
        }
        match judge(&panes, owner, nonce, &context_of_env_path) {
            Plan::Held(why) => return Resolution::Held(why),
            Plan::Orphans(_) | Plan::Retire if child.is_some() && !panes.is_empty() => {
                return Resolution::Held("child tab has no matching provider evidence".into());
            }
            Plan::Orphans(_) if admission.is_some() => {
                return Resolution::Held(
                    "unrecorded execution needs its own close authority".into(),
                );
            }
            Plan::Orphans(orphans) if closed => {
                return Resolution::Held(format!(
                    "unrecorded executions outlived a close {orphans:?}"
                ));
            }
            Plan::Orphans(orphans) => {
                if let Err(why) = close_orphans(target, &witness, orphans).await {
                    return Resolution::Held(why);
                }
                closed = true;
            }
            Plan::Dispose {
                pane_id,
                label,
                root,
            } => {
                let parent_pane_id = match tab_parent {
                    None => None,
                    Some(parent) => {
                        match super::parent_execution(target.pool, owner, target.endpoint, parent)
                            .await
                        {
                            Ok(record) => match record.and_then(|record| record.location) {
                                Some(at) => Some(at.pane_id),
                                None => return Resolution::Held("parent pane missing".into()),
                            },
                            Err(why) => return Resolution::Held(why),
                        }
                    }
                };
                let residue = Residue {
                    parent_pane_id,
                    pane_id,
                    token: (label == owner.logical_key).then(|| nonce.to_owned()),
                    label,
                    root,
                    witness,
                };
                if let Err(why) = dispose(target, residue, admission.clone(), expected).await {
                    return Resolution::Held(why);
                }
            }
            Plan::Adopt { .. } if expected.is_some() => {
                return Resolution::Held("agy boot Pending still has a provider".into());
            }
            Plan::Adopt { pane_id } => return adopt(target, witness, pane_id, created).await,
            Plan::Retire => return retire(target, expected).await,
        }
    }
    Resolution::Held("the channel's panes kept changing".into())
}

/// A turn's resolution of its row's unplaced Pending: `Adopted` or `Retired`, the lease released
/// before the caller launches anew; Held refuses the turn.
pub(crate) fn resolve_for_turn(
    runtime: &tokio::runtime::Handle,
    lease: Result<UnplacedLease, String>,
    target: Unplaced<'_>,
) -> Result<Resolution, String> {
    let held = |why: &str| {
        format!(
            "herdr turn: pending execution {} has no recorded pane and is held: {why}",
            target.nonce
        )
    };
    let lease = lease.map_err(|why| held(&why))?;
    match runtime.block_on(resolve_unplaced(&lease, &target)) {
        Resolution::Held(why) => Err(held(&why)),
        resolved => Ok(resolved),
    }
}

/// The quiet a turn or pass waits out; a test on this thread may shorten it.
pub fn quiet() -> Duration {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(quiet) = QUIET.with(std::cell::Cell::get) {
        return quiet;
    }
    UNPLACED_QUIET
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static QUIET: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

/// `Ok(true)` while the row is still `nonce`'s Pending with no pane; `Ok(false)` once it is retired.
async fn unplaced(
    target: &Unplaced<'_>,
    expected: Option<&HostedExecution>,
) -> Result<bool, String> {
    let current = load_row(target.pool, target.owner, super::CHANNEL_OWNER)
        .await
        .map_err(|error| format!("{error:?}"))?;
    match &current.record {
        HostedRecord::Known(record) if record.execution_nonce == target.nonce => {
            match record.state {
                HostedState::Retired => Ok(false),
                HostedState::Pending
                    if record.location.is_none()
                        && record.expected.is_none()
                        && expected.is_none_or(|expected| expected == record) =>
                {
                    Ok(true)
                }
                _ => Err("the row changed".into()),
            }
        }
        _ => Err("the row changed".into()),
    }
}

async fn dispose(
    target: &Unplaced<'_>,
    residue: Residue,
    admission: Option<Arc<WriteAdmission>>,
    expected: Option<&HostedExecution>,
) -> Result<(), String> {
    if !unplaced(target, expected).await? {
        return Err("the row changed".into());
    }
    let (endpoint, nonce) = (target.endpoint.clone(), target.nonce.to_owned());
    on_blocking_thread(&target.host, move |host| {
        host.dispose_residue(&endpoint, &nonce, &residue, admission.as_deref())
    })
    .await
    .unwrap_or_else(|| Err("residue removal panicked".into()))
}

/// Where execution `nonce` runs and its provider, proven by the launch's own evidence rule.
async fn probe(
    target: &Unplaced<'_>,
    witness: ServerWitness,
    pane_id: String,
    nonce: &str,
    created: SystemTime,
) -> Result<(HostedLocation, ExpectedExecution), String> {
    let location = pane_location(target.endpoint, pane_id);
    let probe = EvidenceProbe {
        location: location.clone(),
        provider: target.owner.provider.clone(),
        execution_nonce: nonce.to_owned(),
        launched_at: created,
        witness,
    };
    match on_blocking_thread(&target.host, move |host| host.launch_evidence(&probe)).await {
        Some(Ok(expected)) => Ok((location, expected)),
        other => Err(format!("provider of {nonce} not proven: {other:?}")),
    }
}

/// Closes each orphan's pane through the terminate service while the row still holds; any
/// refusal, disabled switch or unconfirmed end holds.
async fn close_orphans(
    target: &Unplaced<'_>,
    witness: &ServerWitness,
    orphans: Vec<(String, String)>,
) -> Result<(), String> {
    for (nonce, pane_id) in orphans {
        let created = execution_context(&target.owner.provider, &nonce)?.created_at;
        let (location, expected) =
            probe(target, witness.clone(), pane_id, &nonce, created.into()).await?;
        let orphan = HostedExecution {
            location: Some(location),
            expected: Some(expected),
            ..HostedExecution::pending(
                target.owner.clone(),
                nonce.clone(),
                source_ref(target.owner, &nonce),
            )
        };
        let holds = Box::pin(async { unplaced(target, None).await == Ok(true) });
        (target.close_unrecorded)(&orphan, holds)
            .await
            .map_err(|why| format!("orphan {nonce} not closed: {why}"))?;
    }
    Ok(())
}

/// Records the pane and its probed provider in one CAS; a failed probe writes nothing.
async fn adopt(
    target: &Unplaced<'_>,
    witness: ServerWitness,
    pane_id: String,
    created: SystemTime,
) -> Resolution {
    let (location, expected) = match probe(target, witness, pane_id, target.nonce, created).await {
        Ok(found) => found,
        Err(why) => return Resolution::Held(why),
    };
    let (pool, owner, nonce) = (target.pool, target.owner, target.nonce);
    let recorded = match load_row(pool, owner, super::CHANNEL_OWNER).await {
        Ok(current) => {
            record_launch_evidence_pg(pool, &current, owner, nonce, location, expected).await
        }
        Err(error) => return Resolution::Held(format!("{error:?}")),
    };
    match recorded {
        Ok(HostedCasOutcome::Written) => Resolution::Adopted,
        other => Resolution::Held(format!("adoption not recorded: {other:?}")),
    }
}

async fn retire(target: &Unplaced<'_>, expected: Option<&HostedExecution>) -> Resolution {
    let owner = (target.owner, super::CHANNEL_OWNER);
    let retired =
        retire_own_pending_as(target.pool, owner, target.nonce, None, true, expected).await;
    if retired == Ok(HostedCasOutcome::Written) {
        return Resolution::Retired;
    }
    match unplaced(target, expected).await {
        Ok(false) => Resolution::Retired,
        _ => Resolution::Held(format!("retire not recorded: {retired:?}")),
    }
}

#[cfg(test)]
#[path = "unplaced_tests.rs"]
mod tests;
