mod child_permit;
pub use child_permit::ChildLaunchPermit;
use child_permit::{Ready, WriterPolicy, writer_kind};
pub mod clear_epoch;
#[cfg(unix)]
mod codex_resume;
pub mod direct;
#[cfg(unix)]
pub use codex_resume::operator_codex_start;

#[cfg(unix)]
pub use crate::services::tui_prompt_dedupe::binding_context::hosted_resume::operator_resume_records;
mod endpoint;
mod owner_port;
mod placement;
pub use endpoint::HostedLaunchEndpoint;
mod prepared;
pub mod retire;
pub mod retired_hold;
pub mod runtime_marker;
pub mod unplaced;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use sqlx::PgPool;

use crate::config::runtime_root;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::resume_plan;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedCasOutcome, HostedExecution, HostedLaunch, HostedLocation, HostedLookup, HostedLookupKey,
    HostedObservation, HostedOwner, HostedRecord, HostedState, SourceRef, install_pending_pg,
    load_hosted_execution_pg, retire_pg,
};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::agy_acp::plan::RecordedStdio;
use crate::services::agy_acp::relay::launch::{RelayLaunch, Spec};
use crate::services::claude_tui::hook_output_guard::configured_claude_projects_root;
use crate::services::session_host;
use crate::services::tui_o::cutover::peek_o_owns_tui_output_for_channel;
use crate::services::tui_o::store::OStore;
use crate::services::tui_prompt_dedupe::binding_context::{
    BindingContext, PreparedIncarnation, execution_context, stable_host_identity,
};
#[cfg(any(unix, test, feature = "test-support"))]
pub use owner_port::OwnerPort;

pub(crate) const ENDPOINT_MISSING: &str = "endpoint_missing";
#[cfg(any(test, feature = "test-support"))]
pub const ENDPOINT_MISSING_FOR_TEST: &str = ENDPOINT_MISSING;
pub const RELAY_PLAN_DIFFERS: &str = "relay plan names another owner, kind or endpoint";
const CHANNEL_OWNER: SessionIdentityKind = SessionIdentityKind::DiscordChannel;

pub type RecordedRelay = Option<Arc<RelayLaunch>>;

fn relay_plan(relay: &RecordedRelay) -> Option<&RecordedStdio> {
    relay.as_deref().map(|relay| relay.plan())
}

use runtime_marker::HOST_KIND_TEMP_EXT;
pub(crate) fn hosted_canary(channel: u64) -> bool {
    channel == crate::services::codex_tui::canary::CANARY_CHANNEL
        && crate::config::session_hosts::core_endpoint(channel).is_some()
}

pub fn o_writer_ready(channel: u64, kind: RuntimeHandoffKind) -> bool {
    o_ready_at(runtime_root().as_deref(), channel, kind)
}

fn o_ready_at(runtime_root: Option<&Path>, channel: u64, kind: RuntimeHandoffKind) -> bool {
    o_owns_seeded(runtime_root, channel, kind, || writer_accepts(channel))
}

pub(crate) fn o_bootstrap_base(channel: u64, kind: RuntimeHandoffKind) -> bool {
    o_owns_seeded(runtime_root().as_deref(), channel, kind, || true)
}

fn o_owns_seeded(
    runtime_root: Option<&Path>,
    channel: u64,
    kind: RuntimeHandoffKind,
    accepts: impl FnOnce() -> bool,
) -> bool {
    let owned = peek_o_owns_tui_output_for_channel(channel, Some(kind));
    let seeded = |root| {
        OStore::existing(root)
            .is_some_and(|store| matches!(store.peek_binding_checkpoint(channel), Ok(Some(_))))
    };
    owned == Ok(true) && accepts() && runtime_root.is_some_and(seeded)
}

fn writer_accepts(channel: u64) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(answer) = WRITER_ACCEPTS.with(std::cell::Cell::get) {
        return answer;
    }
    crate::services::tui_o::writer::host::channel_accepts(channel)
}

pub struct HostedLaunchRequest {
    pub child: Option<ChildLaunchPlan>,
    pub endpoint: Option<HostedLaunchEndpoint>,
    pub owner: HostedOwner,
    pub channel_id: Option<u64>,
    pub expected_native_session_id: Option<String>,
    pub resume: bool,
    pub resume_start: Option<crate::services::tui_prompt_dedupe::binding_context::ResumeStart>,
    pub provider_root: Option<PathBuf>,
}

impl HostedLaunchRequest {
    pub fn recorded(owner: &HostedOwner, endpoint: Option<HostedLaunchEndpoint>) -> Self {
        Self {
            child: None,
            endpoint,
            owner: owner.clone(),
            channel_id: owner.channel_id.parse().ok(),
            expected_native_session_id: None,
            resume: false,
            resume_start: None,
            provider_root: None,
        }
    }
}

pub struct HostedLaunchCommand {
    pub cwd: PathBuf,
    pub command: String,
}

impl HostedLaunchCommand {
    pub fn relay(relay: &RelayLaunch) -> Self {
        Self {
            cwd: relay.cwd().to_owned(),
            command: relay.command().to_owned(),
        }
    }
}

impl HostedLaunchCommand {
    pub fn with_exit_status(mut self, context: &Path) -> Self {
        self.command.push_str(
            &crate::services::tui_prompt_dedupe::binding_context::exit_status_suffix(context),
        );
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostedLaunchOutcome {
    Launched {
        execution_nonce: String,
        location: HostedLocation,
    },
    Indeterminate {
        execution_nonce: String,
        detail: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostedLaunchError {
    Unsupported(&'static str),
    Ineligible(String),
    Row(String),
    Occupied(Option<HostedState>),
    RetiredHold(String),
    Prepare(String),
    Pending(String),
    Marker(String),
    NotSent(String),
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static WRITER_ACCEPTS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
pub struct WriterAcceptsGuard(Option<bool>);

#[cfg(any(test, feature = "test-support"))]
pub fn force_writer_accepts(writer_accepts: Option<bool>) -> WriterAcceptsGuard {
    WriterAcceptsGuard(WRITER_ACCEPTS.with(|cell| cell.replace(writer_accepts)))
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for WriterAcceptsGuard {
    fn drop(&mut self) {
        WRITER_ACCEPTS.with(|cell| cell.set(self.0));
    }
}

#[cfg(any(test, feature = "test-support"))]
pub const fn host_kind_temp_ext_for_test() -> &'static str {
    HOST_KIND_TEMP_EXT
}

#[cfg(any(test, feature = "test-support"))]
pub fn o_ready_at_for_test(
    runtime_root: Option<&Path>,
    channel: u64,
    kind: RuntimeHandoffKind,
) -> bool {
    o_ready_at(runtime_root, channel, kind)
}

#[cfg(any(test, feature = "test-support"))]
pub async fn retire_unsent_for_test(
    pool: &PgPool,
    owner: &HostedOwner,
    nonce: &str,
    error: HostedLaunchError,
) -> HostedLaunchError {
    retire_unsent(pool, (owner, CHANNEL_OWNER), nonce, error).await
}

#[cfg(any(test, feature = "test-support"))]
pub fn o_store_for_test(
    runtime_root: &Path,
    channels: &[u64],
) -> (OStore, crate::services::tui_o::store::OEra) {
    use crate::services::tui_o::store::{Initialized, StoreConfig};
    let config = StoreConfig { enabled: true };
    let store = OStore::open_if_enabled(&config, runtime_root)
        .unwrap()
        .unwrap();
    let init = |channel| {
        Ok(Initialized {
            initial_binding_seq: None,
            policy_parent: None,
            channel,
            sources: Vec::new(),
            initial_anchor: 1,
            build_digest: "test".into(),
            at: chrono::Utc::now(),
        })
    };
    let era = store
        .begin_fixture_era(channels, chrono::Utc::now(), init)
        .unwrap();
    (store, era)
}

fn admit(
    endpoint: Option<&HostedLaunchEndpoint>,
) -> Result<&HostedLaunchEndpoint, HostedLaunchError> {
    let filled = |values: [&str; 3]| values.iter().all(|value| !value.trim().is_empty());
    endpoint
        .filter(|e| filled([&e.execution_node, &e.config_key, &e.session_name]))
        .filter(|e| Path::new(&e.socket_addr).is_absolute())
        .ok_or(HostedLaunchError::Unsupported(ENDPOINT_MISSING))
}

pub(crate) fn launch_command_eligible(cwd: &Path, command: &str) -> Result<(), String> {
    if !cwd.is_absolute() || cwd.to_str().is_none() {
        return Err(format!("cwd {} is not an absolute path", cwd.display()));
    }
    if !cwd.is_dir() {
        return Err(format!("cwd {} is not a directory", cwd.display()));
    }
    if command.trim().is_empty() || command.chars().any(char::is_control) {
        return Err("command is not one line of text".to_string());
    }
    Ok(())
}

pub type Prepare<'a> = Box<
    dyn FnOnce(&PreparedIncarnation, &HostedRecord) -> Result<HostedLaunchCommand, String> + 'a,
>;

#[cfg(unix)]
pub type Start<'a> = dyn Fn(
        HostedLaunchRequest,
        Prepare<'_>,
        Option<ResumePreparation>,
    ) -> Result<HostedLaunchOutcome, HostedLaunchError>
    + 'a;

#[cfg(unix)]
pub(crate) type Launcher<'a> = &'a dyn Fn() -> Result<Box<Start<'a>>, String>;

type ResumeRecheck = Box<dyn Fn(Option<&str>) -> bool + Send + Sync>;

pub struct ResumePreparation {
    pub observed: HostedObservation,
    pub plan: resume_plan::Preparation,
    pub recheck: ResumeRecheck,
}

struct Open {
    launching: clear_epoch::Launching,
    endpoint: Option<HostedLaunchEndpoint>,
    fence: Option<crate::services::tmux_common::runtime_hint_fence::RuntimeHintFence>,
    observed: HostedObservation,
}

async fn open(
    pool: &PgPool,
    launch: &HostedLaunchRequest,
    (identity, relay): (SessionIdentityKind, &RecordedRelay),
    preparation: Option<&ResumePreparation>,
) -> Result<Open, HostedLaunchError> {
    let owner = &launch.owner;
    let launching =
        clear_epoch::Launching::for_launch(owner).map_err(HostedLaunchError::Prepare)?;
    let plan = relay_plan(relay);
    let endpoint = match plan {
        Some(plan) if plan.core.is_none() => launch.endpoint.clone(),
        _ => Some(admit(launch.endpoint.as_ref())?.clone()),
    };
    if plan.is_some_and(|plan| {
        (&plan.owner, plan.identity, plan.endpoint()) != (owner, identity, endpoint.as_ref())
    }) {
        return Err(HostedLaunchError::Unsupported(RELAY_PLAN_DIFFERS));
    }
    let fence = if cfg!(windows) && plan.is_some_and(|plan| plan.core.is_none()) {
        None
    } else {
        use crate::services::tmux_common::runtime_hint_fence::RuntimeHintFence;
        let fence = RuntimeHintFence::acquire_async(&owner.logical_key).await;
        Some(fence.map_err(HostedLaunchError::Prepare)?)
    };
    let observed = match preparation {
        Some(prep) => prep.observed.clone(),
        None => load_row(pool, owner, identity).await?,
    };
    Ok(Open {
        launching,
        endpoint,
        fence,
        observed,
    })
}

async fn vacant(
    launch: &HostedLaunchRequest,
    observed: &HostedRecord,
) -> Result<(), HostedLaunchError> {
    match observed {
        HostedRecord::Legacy => {}
        HostedRecord::Known(record) if record.state == HostedState::Retired => {
            #[cfg(unix)]
            {
                retired_hold::before_fresh(&launch.owner, record).await?;
            }
            #[cfg(not(unix))]
            if !record.direct || record.owner != launch.owner {
                return Err(HostedLaunchError::RetiredHold(
                    "retired hold durability is unavailable on this platform".into(),
                ));
            }
        }
        HostedRecord::Known(record) => return Err(HostedLaunchError::Occupied(Some(record.state))),
        HostedRecord::Unknown(_) => return Err(HostedLaunchError::Occupied(None)),
    }
    if (launch.child.as_ref()).is_some_and(|plan| !plan.admits(observed)) {
        return Err(HostedLaunchError::Prepare(
            "child predecessor changed".into(),
        ));
    }
    Ok(())
}

fn child_policy(
    launch: &HostedLaunchRequest,
    endpoint: Option<&HostedLaunchEndpoint>,
    recorded: bool,
) -> Result<Option<(u64, String)>, HostedLaunchError> {
    let Some(child) = &launch.child else {
        return Ok(None);
    };
    let endpoint = endpoint.ok_or(HostedLaunchError::Unsupported(ENDPOINT_MISSING))?;
    let owner = &launch.owner;
    let parent = child
        .check(owner, endpoint)
        .map_err(HostedLaunchError::Prepare)?;
    let has_native = launch.expected_native_session_id.is_some();
    let valid_intent = match owner.provider.as_str() {
        "claude" => has_native,
        "codex" => launch.resume == has_native,
        _ => false,
    };
    let channel = launch.channel_id.map(|channel| channel.to_string());
    if !valid_intent || channel.as_ref() != Some(&owner.channel_id) || recorded {
        return Err(HostedLaunchError::Prepare("invalid child launch".into()));
    }
    let policy = BindingContext::thread_parent_policy(&owner.provider, parent);
    Ok(Some((parent, policy)))
}

struct Reservation<'a> {
    core: Option<HostedLaunch>,
    identity: SessionIdentityKind,
    relay: &'a RecordedRelay,
    policy: Option<String>,
}

pub(crate) struct Reserved {
    pub command: HostedLaunchCommand,
    pub in_flight: Arc<unplaced::LaunchInFlight>,
    pub checked: clear_epoch::Checked,
    _launching: clear_epoch::Launching,
}

pub(crate) async fn reserve_alone(
    pool: &PgPool,
    launch: HostedLaunchRequest,
    prepare: Prepare<'_>,
    preparation: Option<ResumePreparation>,
    core: Option<HostedLaunch>,
    relay: &RecordedRelay,
) -> Result<Reserved, HostedLaunchError> {
    let open = open(pool, &launch, (CHANNEL_OWNER, relay), preparation.as_ref()).await?;
    vacant(&launch, &open.observed.record).await?;
    let child = child_policy(&launch, open.endpoint.as_ref(), relay.is_some())?;
    let how = Reservation {
        core,
        identity: CHANNEL_OWNER,
        relay,
        policy: child.map(|(_, policy)| policy),
    };
    reserve(pool, launch, open, how, prepare, preparation).await
}

async fn reserve(
    pool: &PgPool,
    launch: HostedLaunchRequest,
    open: Open,
    how: Reservation<'_>,
    prepare: impl FnOnce(&PreparedIncarnation, &HostedRecord) -> Result<HostedLaunchCommand, String>,
    preparation: Option<ResumePreparation>,
) -> Result<Reserved, HostedLaunchError> {
    let Open {
        launching,
        endpoint,
        fence,
        observed,
    } = open;
    let identity = how.identity;
    let planned = relay_plan(how.relay);
    let preset_nonce = planned.map(RecordedStdio::nonce);
    let expected_native = launch.expected_native_session_id.as_deref();
    #[cfg(unix)]
    let resume_start = codex_resume::prepare(
        &launch.owner,
        &observed,
        launch.resume,
        expected_native,
        launch.provider_root.as_deref(),
        launch.resume_start.as_ref(),
        preparation
            .as_ref()
            .and_then(|prep| prep.plan.operator.as_ref())
            .map(|pin| &pin.target),
    )
    .map_err(HostedLaunchError::Prepare)?;
    #[cfg(not(unix))]
    let resume_start = None;
    let channel_id = planned
        .and_then(|plan| plan.owner.channel_id.parse().ok())
        .or(launch.channel_id);
    let (owner, child) = (launch.owner, launch.child);
    let incarnation = hosted_incarnation(
        &owner,
        channel_id,
        expected_native,
        launch.resume,
        launch.provider_root,
        (resume_start, preset_nonce, how.policy),
    )
    .map_err(HostedLaunchError::Prepare)?;
    let command = prepare(&incarnation, &observed.record).map_err(HostedLaunchError::Prepare)?;
    launch_command_eligible(&command.cwd, &command.command)
        .map_err(HostedLaunchError::Ineligible)?;
    if let Some(operator) = preparation
        .as_ref()
        .and_then(|prep| prep.plan.operator.as_ref())
        && command.cwd.canonicalize().ok().as_deref() != Some(Path::new(&operator.target.cwd))
    {
        return Err(HostedLaunchError::Ineligible(
            "operator resume worktree changed".into(),
        ));
    }
    let nonce = incarnation.context.execution_nonce.clone();
    let in_flight = unplaced::LaunchInFlight::begin(&nonce);
    let mut pending = prepared::pending(owner.clone(), &nonce, how.relay);
    pending.direct = how.core.is_none();
    let host = how.core.as_ref().map(|core| core.host.clone());
    pending.launch = how.core;
    let root = incarnation.context.provider_root.as_deref();
    let installed = match &preparation {
        Some(prep) if !(prep.recheck)(None) => Ok(HostedCasOutcome::Stale),
        Some(prep) => resume_plan::install_pg(
            pool,
            &observed,
            pending,
            &prep.plan,
            expected_native
                .ok_or_else(|| HostedLaunchError::Prepare("no launch session".into()))?,
            root.and_then(Path::to_str),
            launch.resume,
        )
        .await
        .map_err(|error| error.to_string()),
        None => install_pending_pg(pool, &observed, pending)
            .await
            .map_err(|error| format!("{error:?}")),
    };
    match installed {
        Ok(HostedCasOutcome::Written) => {}
        Ok(HostedCasOutcome::Stale) => {
            return Err(HostedLaunchError::Pending(
                "row changed since it was read".into(),
            ));
        }
        Err(error) => return Err(HostedLaunchError::Pending(error)),
    }
    crate::services::tui_prompt_dedupe::install_hosted_execution(&owner.logical_key, &nonce);
    let markers = host
        .map_or(Ok(()), |host| record_host_marker(&owner.logical_key, &host))
        .map_err(HostedLaunchError::Marker);
    #[cfg(unix)]
    let markers = markers.and_then(|()| {
        crate::services::tmux_common::spawn_markers::stamp_spawn_markers(
            &owner.logical_key,
            Some(&incarnation),
        )
        .map_err(|error| HostedLaunchError::Marker(error.to_string()))
    });
    let markers = match (markers, &fence) {
        (Ok(_), Some(fence)) => {
            runtime_marker::clear_fresh(&owner, &nonce, fence).map_err(HostedLaunchError::Marker)
        }
        (markers, _) => markers.map(|_| ()),
    };
    drop(fence);
    if let Err(error) = markers {
        return Err(retire_unsent(pool, (&owner, identity), &nonce, error).await);
    }
    let mut checked = match launching.scope().check_epoch() {
        Ok(checked) => checked,
        Err(detail) => {
            return Err(retire_unsent(
                pool,
                (&owner, identity),
                &nonce,
                HostedLaunchError::NotSent(detail),
            )
            .await);
        }
    };
    if preparation.is_some() || child.is_some() {
        let (pool, owner, nonce) = (pool.clone(), owner.clone(), nonce.clone());
        let endpoint = endpoint.clone();
        checked.1 = Some(Box::new(move || {
            let current = tokio::runtime::Handle::current().block_on(async {
                if child.as_ref().is_some_and(|child| endpoint.as_ref().is_none_or(|at| child.check(&owner, at).is_err())) { return false; }
                (match &preparation {None=>true, Some(preparation)=>resume_plan::clear_generation_pg(&pool, &owner).await.ok() == Some(preparation.plan.clear_generation)})
                    && matches!(load_row(&pool, &owner, identity).await, Ok(row)
                        if matches!(row.record, HostedRecord::Known(ref r)
                            if r.owner == owner && r.execution_nonce == nonce && r.state == HostedState::Pending))
            });
            current
                && preparation
                    .as_ref()
                    .is_none_or(|prep| (prep.recheck)(Some(&nonce)))
        }));
    }
    Ok(Reserved {
        command,
        in_flight,
        checked,
        _launching: launching,
    })
}

pub(crate) async fn retire_unsent(
    pool: &PgPool,
    (owner, kind): (&HostedOwner, SessionIdentityKind),
    nonce: &str,
    error: HostedLaunchError,
) -> HostedLaunchError {
    let retired = retire_own_pending_as(pool, (owner, kind), nonce, None).await;
    if retired != Ok(HostedCasOutcome::Written) {
        tracing::warn!(
            nonce,
            ?retired,
            ?error,
            "hosted launch: unsent Pending kept"
        );
    } else if let Err(why) = runtime_marker::clear(owner, nonce).await {
        tracing::warn!(nonce, %why, "hosted launch: unsent retire kept its runtime hint");
    }
    error
}

pub async fn retire_own_pending(
    pool: &PgPool,
    owner: &HostedOwner,
    nonce: &str,
    placed: Option<&HostedLocation>,
) -> Result<HostedCasOutcome, String> {
    retire_own_pending_as(pool, (owner, CHANNEL_OWNER), nonce, placed).await
}

pub fn relay_spec(record: &HostedExecution) -> Option<Spec> {
    let owner = &record.owner;
    let identity = (
        owner.runtime_root.as_str(),
        record.execution_nonce.as_str(),
        owner.owner_node.as_str(),
    );
    let source = record.source_ref.initial_source.as_deref();
    RelayLaunch::owned_spec(identity, source, &owner.channel_id)
        .ok()
        .flatten()
}

pub fn relay_inactive(record: &HostedExecution) -> std::io::Result<bool> {
    let owner = &record.owner;
    RelayLaunch::inactive(
        &owner.runtime_root,
        &record.execution_nonce,
        &owner.channel_id,
        &owner.owner_node,
        record.source_ref.initial_source.as_deref(),
    )
}

pub fn note_ended(owner: &HostedOwner) {
    if let Ok(channel) = owner.channel_id.parse() {
        session_host::terminal_choice::note_provider_live(channel, &owner.provider, None);
    }
}

async fn retire_own_pending_as(
    pool: &PgPool,
    (owner, kind): (&HostedOwner, SessionIdentityKind),
    nonce: &str,
    placed: Option<&HostedLocation>,
) -> Result<HostedCasOutcome, String> {
    let current = load_row(pool, owner, kind)
        .await
        .map_err(|row| format!("{row:?}"))?;
    match &current.record {
        HostedRecord::Known(record)
            if record.state == HostedState::Pending
                && record.execution_nonce == nonce
                && record.location.as_ref() == placed
                && record.expected.is_none() =>
        {
            let retired = retire_pg(pool, &current, owner, nonce).await;
            if retired == Ok(HostedCasOutcome::Written) {
                note_ended(owner);
            }
            retired.map_err(|e| format!("{e:?}"))
        }
        _ => Err("the row is no longer this launch's Pending".into()),
    }
}

async fn lookup_row(pool: &PgPool, owner: &HostedOwner, kind: SessionIdentityKind) -> HostedLookup {
    let identity = CanonicalSessionIdentity {
        kind,
        discord_token_hash: &owner.discord_token_hash,
        channel_id: &owner.channel_id,
    };
    let key = HostedLookupKey::Canonical {
        provider: &owner.provider,
        identity,
    };
    load_hosted_execution_pg(pool, key).await
}

async fn load_row(
    pool: &PgPool,
    owner: &HostedOwner,
    kind: SessionIdentityKind,
) -> Result<HostedObservation, HostedLaunchError> {
    match lookup_row(pool, owner, kind).await {
        HostedLookup::Found(observed) => Ok(observed),
        other => Err(HostedLaunchError::Row(format!("{other:?}"))),
    }
}

fn hosted_incarnation(
    owner: &HostedOwner,
    channel_id: Option<u64>,
    expected_native_session_id: Option<&str>,
    resume: bool,
    provider_root: Option<PathBuf>,
    (resume_start, preset_nonce, source_policy): (
        Option<crate::services::tui_prompt_dedupe::binding_context::ResumeStart>,
        Option<String>,
        Option<String>,
    ),
) -> Result<PreparedIncarnation, String> {
    let context = BindingContext {
        schema: 1,
        provider: owner.provider.clone(),
        created_at: chrono::Utc::now(),
        execution_nonce: preset_nonce.unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string()),
        tmux_session: owner.logical_key.clone(),
        channel_id,
        owner_runtime_root: session_host::current_tmux_owner_marker(),
        host: stable_host_identity(),
        expected_native_session_id: expected_native_session_id.map(str::to_owned),
        launch_mode: if resume { "resume" } else { "fresh" }.to_owned(),
        provider_root: match owner.provider.as_str() {
            "claude" => provider_root.or_else(configured_claude_projects_root),
            _ => provider_root,
        },
        first_prompt_digest: None,
        source_policy,
        resume_start,
    };
    PreparedIncarnation::create(context).map_err(|error| format!("create binding context: {error}"))
}

fn record_host_marker(logical_key: &str, host: &str) -> Result<(), String> {
    let path = session_host::session_temp_path(logical_key, HOST_KIND_TEMP_EXT);
    std::fs::write(&path, host).map_err(|error| format!("{path}: {error}"))
}

#[cfg(any(test, feature = "test-support"))]
#[cfg(unix)]
#[path = "hosted_launch/retired_hold/tests.rs"]
pub mod retired_durability_tests;
fn source_ref(owner: &HostedOwner, nonce: &str) -> SourceRef {
    SourceRef {
        runtime_root: owner.runtime_root.clone(),
        channel: owner.channel_id.clone(),
        provider: owner.provider.clone(),
        logical_key: owner.logical_key.clone(),
        execution_nonce: nonce.to_string(),
        initial_source: None,
        baseline_event_seq: None,
    }
}

fn verify_parent(
    owner: &HostedOwner,
    endpoint: &HostedLaunchEndpoint,
    parent: u64,
) -> Result<(), String> {
    let channel = owner.channel_id.parse::<u64>().map_err(|e| e.to_string())?;
    if (owner.provider != "claude" && owner.provider != "codex")
        || endpoint.execution_node != owner.owner_node
        || runtime_root().as_deref() != Some(Path::new(&owner.runtime_root))
    {
        return Err("child execution owner changed".into());
    }
    placement::verify_parent(channel, endpoint, parent)
}

pub(crate) struct UnsentChild {
    record: HostedExecution,
}

#[cfg(unix)]
impl UnsentChild {
    pub(crate) fn of(record: &HostedExecution, parent: u64, unsent: bool) -> Result<Self, String> {
        let nonce = &record.execution_nonce;
        let context = execution_context("claude", nonce)?;
        if record.state != HostedState::Retired
            || !unsent
            || context.claude_thread_writer_parent() != Some(parent)
            || context.tmux_session != record.owner.logical_key
            || context
                .channel_id
                .map(|channel| channel.to_string())
                .as_ref()
                != Some(&record.owner.channel_id)
            || context.owner_runtime_root != session_host::current_tmux_owner_marker()
            || context.expected_native_session_id.is_none()
        {
            return Err("no proof of an unsent child".into());
        }
        Ok(Self {
            record: record.clone(),
        })
    }
}

pub struct ChildLaunchPlan {
    writer_policy: WriterPolicy,
    ready: Ready,
    owner: HostedOwner,
    endpoint: HostedLaunchEndpoint,
    parent: u64,
    permit: Option<ChildLaunchPermit>,
    prior: HostedRecord,
}

impl ChildLaunchPermit {
    #[cfg(unix)]
    pub(crate) fn eligible(
        channel: u64,
        parent: u64,
        execution: bool,
        read: &Result<Option<HostedObservation>, String>,
        writer_policy: WriterPolicy,
        ready: Ready,
    ) -> bool {
        let fresh = match read {
            Ok(None) => true,
            Ok(Some(row)) => row.record == HostedRecord::Legacy,
            Err(_) => false,
        };
        execution && fresh && Self::late(channel, parent, writer_policy, ready).is_some()
    }

    #[cfg(unix)]
    fn late(channel: u64, parent: u64, writer_policy: WriterPolicy, ready: Ready) -> Option<Self> {
        Self::fresh(
            channel,
            parent,
            writer_policy,
            ready,
            BindingContext::claude_thread_writer_policy(parent),
        )
    }
}

impl ChildLaunchPlan {
    #[cfg(unix)]
    pub(crate) fn issue(
        owner: &HostedOwner,
        endpoint: &HostedLaunchEndpoint,
        parent: u64,
        read: &Result<Option<HostedObservation>, String>,
        unsent: Option<UnsentChild>,
        writer_policy: WriterPolicy,
        ready: Ready,
    ) -> Result<Self, String> {
        verify_parent(owner, endpoint, parent)?;
        let channel = owner.channel_id.parse::<u64>().map_err(|e| e.to_string())?;
        let prior = match read {
            Ok(None) => HostedRecord::Legacy,
            Ok(Some(row)) => row.record.clone(),
            Err(error) => return Err(error.clone()),
        };
        match &prior {
            HostedRecord::Legacy if unsent.is_none() => {}
            HostedRecord::Known(record)
                if record.state == HostedState::Retired
                    && record.owner == *owner
                    && unsent.as_ref().is_none_or(|proof| proof.record == **record) => {}
            _ => return Err("child predecessor is not eligible".into()),
        }
        let permit = if ready(channel, writer_kind(&owner.provider)) {
            None
        } else {
            let eligible =
                owner.provider == "claude" && (prior == HostedRecord::Legacy || unsent.is_some());
            Some(
                eligible
                    .then(|| ChildLaunchPermit::late(channel, parent, writer_policy, ready))
                    .flatten()
                    .ok_or("child writer is neither ready nor eligible for first launch")?,
            )
        };
        Ok(Self {
            writer_policy,
            ready,
            owner: owner.clone(),
            endpoint: endpoint.clone(),
            parent,
            permit,
            prior,
        })
    }

    pub(crate) fn admits(&self, record: &HostedRecord) -> bool {
        &self.prior == record
    }

    pub(crate) fn check(
        &self,
        owner: &HostedOwner,
        endpoint: &HostedLaunchEndpoint,
    ) -> Result<u64, String> {
        if self.owner != *owner || self.endpoint != *endpoint {
            return Err("child launch identity changed".into());
        }
        verify_parent(owner, endpoint, self.parent)?;
        let channel = owner.channel_id.parse::<u64>().map_err(|e| e.to_string())?;
        let authorized = match &self.permit {
            None => (self.ready)(channel, writer_kind(&owner.provider)),
            #[cfg(unix)]
            Some(fresh) => {
                fresh.parent() == self.parent
                    && ChildLaunchPermit::late(channel, self.parent, self.writer_policy, self.ready)
                        .is_some()
            }
            #[cfg(not(unix))]
            Some(_) => false,
        };
        authorized
            .then_some(self.parent)
            .ok_or_else(|| "child writer admission changed".into())
    }
}

#[cfg(unix)]
pub(crate) fn check_child(
    child: Option<&ChildLaunchPlan>,
    owner: &HostedOwner,
    endpoint: &HostedLaunchEndpoint,
    row: Option<&HostedRecord>,
    error: &str,
) -> Result<(), String> {
    if let Some(plan) = child {
        plan.check(owner, endpoint)?;
        if !plan.admits(row.unwrap_or(&HostedRecord::Legacy)) {
            return Err(error.into());
        }
    }
    Ok(())
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::*;

    pub async fn load_channel_row(
        pool: &PgPool,
        owner: &HostedOwner,
    ) -> Result<HostedObservation, HostedLaunchError> {
        load_row(pool, owner, CHANNEL_OWNER).await
    }
}
