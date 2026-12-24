//! Herdr launch preparation for one channel's canonical row.
//! Durable Pending and user-default grants precede create; retries only probe.

mod child_permit;
pub use child_permit::ChildLaunchPermit;
use child_permit::{Ready, WriterPolicy, writer_kind};
pub mod clear_epoch;
#[cfg(unix)]
mod codex_resume;
#[cfg(unix)]
pub use codex_resume::operator_codex_start;

#[cfg(unix)]
pub use crate::services::tui_prompt_dedupe::binding_context::herdr_resume::operator_resume_records;
mod owner_port;
mod placement;
pub mod policy;

pub use policy::HerdrLaunchEndpoint;
pub use policy::HerdrPlacement;
mod prepared;
#[cfg(unix)]
pub mod retire;
pub mod retired_hold;
pub mod runtime_marker;
pub mod unplaced;

use policy::{LaunchGrantStore, PermitFuture, UserDefaultCreateRequest};

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use sqlx::PgPool;

use crate::config::runtime_root;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::resume_plan;
use crate::db::dispatched_sessions::hosted_execution::{
    ExpectedExecution, HostedCasOutcome, HostedExecution, HostedLocation, HostedLookup,
    HostedLookupKey, HostedObservation, HostedOwner, HostedRecord, HostedState, SourceRef,
    install_pending_pg, load_hosted_execution_pg, record_launch_evidence_pg,
    record_pane_location_pg, retire_pg,
};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::agy_acp::plan::RecordedStdio;
use crate::services::claude_tui::hook_output_guard::configured_claude_projects_root;
use crate::services::session_host::{self, EvidenceGap, HostKind, ServerWitness};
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
/// The row kind of a channel's canonical owner: every launch but a planned relay's.
const CHANNEL_OWNER: SessionIdentityKind = SessionIdentityKind::DiscordChannel;

/// The recorded relay a launch starts in its pane; none on a host without recorded stdio.
#[cfg(unix)]
pub type RecordedRelay = Option<Arc<crate::services::agy_acp::relay::launch::RelayLaunch>>;
#[cfg(not(unix))]
pub type RecordedRelay = Option<std::convert::Infallible>;

#[cfg(unix)]
fn relay_plan(relay: &RecordedRelay) -> Option<&RecordedStdio> {
    relay.as_deref().map(|relay| relay.plan())
}

#[cfg(not(unix))]
fn relay_plan(relay: &RecordedRelay) -> Option<&RecordedStdio> {
    relay.as_ref().map(|never| match *never {})
}
const HOST_KIND_TEMP_EXT: &str = "host_kind";
/// What Herdr gives every pane process, with identity keys first.
pub const HERDR_PANE_ENV: [&str; 8] = [
    "HERDR_ENV",
    "HERDR_PANE_ID",
    "HERDR_BIN_PATH",
    "HERDR_SOCKET_PATH",
    "HERDR_SESSION",
    "HERDR_TAB_ID",
    "HERDR_WORKSPACE_ID",
    "HERDR_CONFIG_PATH",
];

pub(crate) const HERDR_PROVIDER_ENV: (&[&str], &[&str]) = HERDR_PANE_ENV.split_at(2);

/// Whether `channel` is the Codex canary and configured for Herdr: the one channel whose retired
/// execution a blocked writer may bootstrap.
pub(crate) fn herdr_canary(channel: u64) -> bool {
    channel == crate::services::codex_tui::canary::CANARY_CHANNEL
        && crate::config::session_hosts::has_herdr_endpoint(channel)
}

/// Whether the channel's O writer could take a Herdr turn of `kind`'s provider now.
pub fn o_writer_ready(channel: u64, kind: RuntimeHandoffKind) -> bool {
    o_ready_at(runtime_root().as_deref(), channel, kind)
}

/// O owns the channel's output, its writer accepts work, and its store holds a binding
/// checkpoint, which only a found baseline or an applied binding writes; the store is not opened.
fn o_ready_at(runtime_root: Option<&Path>, channel: u64, kind: RuntimeHandoffKind) -> bool {
    o_owns_seeded(runtime_root, channel, kind, || writer_accepts(channel))
}

/// O ownership and the binding checkpoint without the writer's acceptance, which a blocked writer
/// gains only from the launch it waits for.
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HerdrCreateOutcome {
    Created {
        pane_id: String,
    },
    /// Nothing reached the server.
    NotSent(String),
    /// The server may have acted without a usable reply: lost ACK, wrong id, remote error.
    Indeterminate(String),
    /// Workspace setup failed before provider input. Keep the Pending unplaced so recovery can
    /// find the shell by its launch marker or token and dispose of it before retrying.
    CreatedWithoutCommand {
        pane_id: String,
        detail: String,
    },
    /// The pane exists but its command was not confirmed to start (cwd mismatch, policy lost,
    /// unclear input reply). The pane is recorded; nothing is resent or killed.
    CreatedUnconfirmed {
        pane_id: String,
        detail: String,
    },
}

/// What launch evidence must tie together: the pane, the execution, and the server the
/// launch was sent to, after which the provider started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceProbe {
    pub location: HostedLocation,
    pub provider: String,
    pub execution_nonce: String,
    pub launched_at: SystemTime,
    pub witness: ServerWitness,
}

/// Herdr calls of one launch. They run on a blocking thread with no DB transaction open.
pub trait HerdrLaunchHost: Send + Sync {
    fn create_permit<'a>(&'a self, _: &'a HerdrLaunchEndpoint) -> PermitFuture<'a> {
        Box::pin(async { Err("user-default policy source unavailable".into()) })
    }
    fn remember_grant(&self, _: session_host::policy::permit::LaunchAdmissionGrant) {}
    fn grants(&self) -> &dyn LaunchGrantStore {
        &policy::UNINTRODUCED
    }
    fn current_witness(&self, _: &HerdrLaunchEndpoint) -> Result<ServerWitness, String> {
        Err("peer unavailable".into())
    }
    fn parent_workspace(
        &self,
        _: &HerdrLaunchEndpoint,
        _: &policy::ParentExecutionIdentity,
        _: &ServerWitness,
    ) -> Result<Option<String>, String> {
        Err("parent workspace observation unsupported".into())
    }
    fn child_panes(
        &self,
        _: &HerdrLaunchEndpoint,
        _: &str,
        _: &ServerWitness,
    ) -> Result<Vec<unplaced::ChannelPane>, String> {
        Err("child tab observation unsupported".into())
    }
    fn create_user_default(&self, _: &UserDefaultCreateRequest) -> HerdrCreateOutcome {
        HerdrCreateOutcome::NotSent("user-default create adapter unavailable".into())
    }

    /// Root shell and provider of the pane as launch evidence, from reads only, or why not.
    fn launch_evidence(&self, probe: &EvidenceProbe) -> Result<ExpectedExecution, EvidenceGap>;
    /// The server an unplaced launch's panes are read and removed on, under that endpoint's write
    /// policy for execution `nonce`.
    fn unplaced_witness(
        &self,
        _: &HerdrLaunchEndpoint,
        _nonce: &str,
    ) -> Result<ServerWitness, String> {
        Err("unplaced resolution unsupported".into())
    }
    /// Every pane of `logical_key`'s workspaces on `endpoint`, each answer from `witness`'s server.
    fn channel_panes(
        &self,
        _: &HerdrLaunchEndpoint,
        _logical_key: &str,
        _: &ServerWitness,
    ) -> Result<Vec<unplaced::ChannelPane>, String> {
        Err("channel pane listing unsupported".into())
    }
    /// Closes execution `nonce`'s create residue under that endpoint's write policy, then confirms
    /// the pane and its root shell are gone.
    fn dispose_residue(
        &self,
        _: &HerdrLaunchEndpoint,
        _nonce: &str,
        _: &unplaced::Residue,
        _: Option<&crate::services::session_host::herdr::contract::WriteAdmission>,
    ) -> Result<(), String> {
        Err("residue disposal unsupported".into())
    }
}

pub struct HerdrLaunch {
    pub child: Option<ChildLaunchPlan>,
    pub endpoint: Option<HerdrLaunchEndpoint>,
    pub owner: HostedOwner,
    pub channel_id: Option<u64>,
    pub expected_native_session_id: Option<String>,
    pub resume: bool,
    pub resume_start: Option<crate::services::tui_prompt_dedupe::binding_context::ResumeStart>,
    /// Where the provider's hooks may name a transcript; a Claude launch reads its own setting.
    pub provider_root: Option<PathBuf>,
}

pub struct HerdrLaunchCommand {
    pub cwd: PathBuf,
    pub command: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HerdrLaunchOutcome {
    /// The pane location is stored; `evidence` tells whether its process stamps are too.
    Launched {
        execution_nonce: String,
        location: HostedLocation,
        evidence: Result<(), EvidenceGap>,
    },
    /// The pane may exist unrecorded. Pending stays and nothing is resent; a later turn or
    /// restart pass resolves it ([`unplaced`]).
    Indeterminate {
        execution_nonce: String,
        detail: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HerdrLaunchError {
    /// Refused before any I/O.
    Unsupported(&'static str),
    /// The prepared cwd or command cannot run in a pane; refused before Pending.
    Ineligible(String),
    /// The canonical row is missing, unreadable or conflicting.
    Row(String),
    /// The row holds a Pending, Bound or unreadable record (`None`).
    Occupied(Option<HostedState>),
    /// The retired predecessor's input hold is not confirmed durably absent.
    RetiredHold(String),
    Prepare(String),
    /// The grant store cannot establish whether authority was recorded.
    GrantUnavailable(String),
    /// Pending did not commit; nothing was created.
    Pending(String),
    /// Pending committed without its markers; nothing was created, so its Pending is retired.
    Marker(String),
    /// The create request never left, so no pane can exist and its Pending is retired.
    NotSent(String),
    /// The Pending pane still has no launch evidence; nothing was created, typed or removed.
    Evidence(EvidenceGap),
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static WRITER_ACCEPTS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Stands in for the writer's readiness on this thread until dropped.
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
    error: HerdrLaunchError,
) -> HerdrLaunchError {
    retire_unsent(pool, (owner, CHANNEL_OWNER), nonce, error).await
}

/// An O store sealed over `channels` with no checkpoint yet, as a writer's first start leaves it.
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

/// First step of every Herdr launch; it reads nothing and refuses an incomplete endpoint.
fn admit(endpoint: Option<&HerdrLaunchEndpoint>) -> Result<&HerdrLaunchEndpoint, HerdrLaunchError> {
    let filled = |values: [&str; 3]| values.iter().all(|value| !value.trim().is_empty());
    endpoint
        .filter(|e| filled([&e.execution_node, &e.config_key, &e.herdr_session]))
        .filter(|e| Path::new(&e.socket_addr).is_absolute())
        .ok_or(HerdrLaunchError::Unsupported(ENDPOINT_MISSING))
}

/// The initial create label and the legacy label for workspaces that predate launch metadata.
pub fn workspace_marker(logical_key: &str, nonce: &str) -> String {
    format!("{logical_key}#{nonce}")
}

/// An existing absolute cwd and one line of command, since the command is typed into the
/// pane followed by Enter. Herdr opens a missing cwd in HOME without an error.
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

pub(crate) fn unset_herdr_env(keep_identity: bool) -> String {
    let (identity, other) = HERDR_PROVIDER_ENV;
    let (remove, preserve) = if keep_identity {
        let keys = identity.join("|");
        (
            other,
            format!(r#"case "$adk_herdr_key" in {keys}) continue ;; esac; "#),
        )
    } else {
        (HERDR_PANE_ENV.as_slice(), String::new())
    };
    format!(
        r#"unset {} && for adk_herdr_key in $(/usr/bin/env | LC_ALL=C /usr/bin/sed -n 's/^\(HERDR_[A-Za-z0-9_]*\)=.*/\1/p'); do {preserve}unset "$adk_herdr_key"; done && unset adk_herdr_key"#,
        remove.join(" ")
    )
}

pub fn unset_herdr_env_before_exec(script: &str) -> Result<String, String> {
    let exec = script
        .find("\nexec ")
        .ok_or("launch script has no provider exec")?
        + 1;
    let (setup, command) = script.split_at(exec);
    Ok(format!("{setup}{} &&\n{command}", unset_herdr_env(true)))
}

/// Prepares and starts one Herdr execution for `launch.owner`'s canonical channel row.
pub async fn launch_herdr_session(
    pool: &PgPool,
    launch: HerdrLaunch,
    prepare: impl FnOnce(&PreparedIncarnation) -> Result<HerdrLaunchCommand, String>,
    host: Arc<dyn HerdrLaunchHost>,
) -> Result<HerdrLaunchOutcome, HerdrLaunchError> {
    launch_with_preparation(pool, launch, prepare, host, None).await
}

/// Builds the command of a prepared incarnation from the record its launch replaces.
#[cfg(unix)]
pub(crate) type Prepare<'a> =
    Box<dyn FnOnce(&PreparedIncarnation, &HostedRecord) -> Result<HerdrLaunchCommand, String> + 'a>;

/// Starts a prepared launch on the host its turn runs on.
#[cfg(unix)]
pub(crate) type Start<'a> = dyn Fn(
        HerdrLaunch,
        Prepare<'_>,
        Option<ResumePreparation>,
    ) -> Result<HerdrLaunchOutcome, HerdrLaunchError>
    + 'a;

/// Finds the host a launch starts on, before anything is retired for it.
#[cfg(unix)]
pub(crate) type Launcher<'a> = &'a dyn Fn() -> Result<Box<Start<'a>>, String>;

#[cfg(unix)]
pub(crate) async fn launch_from_predecessor(
    pool: &PgPool,
    launch: HerdrLaunch,
    prepare: Prepare<'_>,
    host: Arc<dyn HerdrLaunchHost>,
    preparation: Option<ResumePreparation>,
) -> Result<HerdrLaunchOutcome, HerdrLaunchError> {
    let authority = (CHANNEL_OWNER, None);
    launch_as(pool, launch, authority, prepare, host, preparation).await
}

type ResumeRecheck = Box<dyn Fn(Option<&str>) -> bool + Send + Sync>;

pub(crate) struct ResumePreparation {
    pub observed: HostedObservation,
    pub plan: resume_plan::Preparation,
    pub recheck: ResumeRecheck,
}

pub(crate) async fn launch_with_preparation(
    pool: &PgPool,
    launch: HerdrLaunch,
    prepare: impl FnOnce(&PreparedIncarnation) -> Result<HerdrLaunchCommand, String>,
    host: Arc<dyn HerdrLaunchHost>,
    preparation: Option<ResumePreparation>,
) -> Result<HerdrLaunchOutcome, HerdrLaunchError> {
    let authority = (CHANNEL_OWNER, None);
    launch_as(
        pool,
        launch,
        authority,
        |incarnation, _| prepare(incarnation),
        host,
        preparation,
    )
    .await
}

#[cfg(all(unix, any(test, feature = "test-support")))]
pub mod test_support {
    use super::*;

    pub async fn load_channel_row(
        pool: &PgPool,
        owner: &HostedOwner,
    ) -> Result<HostedObservation, HerdrLaunchError> {
        load_row(pool, owner, CHANNEL_OWNER).await
    }

    pub async fn launch_with_operator_preparation(
        pool: &PgPool,
        launch: HerdrLaunch,
        prepare: impl FnOnce(&PreparedIncarnation) -> Result<HerdrLaunchCommand, String>,
        host: Arc<dyn HerdrLaunchHost>,
        operator: Option<(HostedObservation, resume_plan::OperatorResume)>,
    ) -> Result<HerdrLaunchOutcome, HerdrLaunchError> {
        let preparation = operator.map(|(observed, operator)| ResumePreparation {
            observed,
            plan: resume_plan::Preparation {
                clear_generation: operator.target.clear_generation,
                clear_token: operator.target.clear_token,
                original: None,
                target: None,
                pin: None,
                deadline: chrono::Utc::now() + chrono::TimeDelta::seconds(30),
                profile: operator.target.profile.clone(),
                spent: None,
                operator: Some(operator),
            },
            recheck: Box::new(|_| true),
        });
        launch_with_preparation(pool, launch, prepare, host, preparation).await
    }
}

/// Like [`launch_herdr_session`] for the destination's canonical row of kind `identity`.
/// A `relay` plan must match the owner, kind and endpoint. It sets the nonce and validates create.
pub async fn launch_herdr_session_as(
    pool: &PgPool,
    launch: HerdrLaunch,
    authority: (SessionIdentityKind, RecordedRelay),
    prepare: impl FnOnce(&PreparedIncarnation) -> Result<HerdrLaunchCommand, String>,
    host: Arc<dyn HerdrLaunchHost>,
) -> Result<HerdrLaunchOutcome, HerdrLaunchError> {
    Box::pin(launch_as(
        pool,
        launch,
        authority,
        |incarnation, _| prepare(incarnation),
        host,
        None,
    ))
    .await
}

/// The row one launch replaces, read under the hint fence of its logical session.
struct Open {
    launching: clear_epoch::Launching,
    endpoint: HerdrLaunchEndpoint,
    fence: crate::services::tmux_common::runtime_hint_fence::RuntimeHintFence,
    observed: HostedObservation,
}

async fn open(
    pool: &PgPool,
    launch: &HerdrLaunch,
    (identity, relay): (SessionIdentityKind, &RecordedRelay),
    preparation: Option<&ResumePreparation>,
) -> Result<Open, HerdrLaunchError> {
    let owner = &launch.owner;
    let launching = clear_epoch::Launching::for_launch(owner).map_err(HerdrLaunchError::Prepare)?;
    let endpoint = admit(launch.endpoint.as_ref())?.clone();
    if relay_plan(relay).is_some_and(|plan| {
        (&plan.owner, plan.identity, &plan.endpoint) != (owner, identity, &endpoint)
    }) {
        return Err(HerdrLaunchError::Unsupported(RELAY_PLAN_DIFFERS));
    }
    let fence = crate::services::tmux_common::runtime_hint_fence::RuntimeHintFence::acquire_async(
        &owner.logical_key,
    )
    .await
    .map_err(HerdrLaunchError::Prepare)?;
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

/// A new execution takes a row that holds none, after its retired predecessor's hold is gone.
async fn vacant(launch: &HerdrLaunch, observed: &HostedRecord) -> Result<(), HerdrLaunchError> {
    match observed {
        HostedRecord::Legacy => {}
        HostedRecord::Known(record) if record.state == HostedState::Retired => {
            #[cfg(unix)]
            {
                retired_hold::before_fresh(&launch.owner, record).await?;
            }
            #[cfg(not(unix))]
            return Err(HerdrLaunchError::RetiredHold(
                "retired hold durability is unavailable on this platform".into(),
            ));
        }
        HostedRecord::Known(record) => return Err(HerdrLaunchError::Occupied(Some(record.state))),
        HostedRecord::Unknown(_) => return Err(HerdrLaunchError::Occupied(None)),
    }
    if (launch.child.as_ref()).is_some_and(|plan| !plan.admits(observed)) {
        return Err(HerdrLaunchError::Prepare(
            "child predecessor changed".into(),
        ));
    }
    Ok(())
}

/// The parent of a child launch and the writer policy its binding context names.
fn child_policy(
    launch: &HerdrLaunch,
    endpoint: &HerdrLaunchEndpoint,
    recorded: bool,
) -> Result<Option<(u64, String)>, HerdrLaunchError> {
    let Some(child) = &launch.child else {
        return Ok(None);
    };
    let owner = &launch.owner;
    let parent = child
        .check(owner, endpoint)
        .map_err(HerdrLaunchError::Prepare)?;
    let has_native = launch.expected_native_session_id.is_some();
    let valid_intent = match owner.provider.as_str() {
        "claude" => !launch.resume && has_native,
        "codex" => launch.resume == has_native,
        _ => false,
    };
    let channel = launch.channel_id.map(|channel| channel.to_string());
    if !valid_intent || channel.as_ref() != Some(&owner.channel_id) || recorded {
        return Err(HerdrLaunchError::Prepare("invalid child launch".into()));
    }
    let policy = BindingContext::thread_parent_policy(&owner.provider, parent);
    Ok(Some((parent, policy)))
}

/// What a launch reserves its row with.
struct Reservation<'a> {
    host: HostKind,
    identity: SessionIdentityKind,
    relay: &'a RecordedRelay,
    /// A child's writer policy.
    policy: Option<String>,
    /// The parent execution a child's tab was planned beside, read again right before the create.
    beside: Option<Option<HostedExecution>>,
}

/// A launch whose Pending row, markers and epoch are in place, before anything is created.
pub(crate) struct Reserved {
    pub owner: HostedOwner,
    pub endpoint: HerdrLaunchEndpoint,
    pub command: HerdrLaunchCommand,
    /// Held until this launch and its create worker are both done, so no resolver judges it.
    pub in_flight: Arc<unplaced::LaunchInFlight>,
    pub checked: clear_epoch::Checked,
    _launching: clear_epoch::Launching,
}

/// Reserves a launch on a session core, whose sessions stand alone: no pane is probed or placed.
#[cfg(unix)]
pub(crate) async fn reserve_alone(
    pool: &PgPool,
    launch: HerdrLaunch,
    prepare: Prepare<'_>,
    preparation: Option<ResumePreparation>,
    host: HostKind,
) -> Result<Reserved, HerdrLaunchError> {
    let open = open(pool, &launch, (CHANNEL_OWNER, &None), preparation.as_ref()).await?;
    vacant(&launch, &open.observed.record).await?;
    let child = child_policy(&launch, &open.endpoint, false)?;
    let how = Reservation {
        host,
        identity: CHANNEL_OWNER,
        relay: &None,
        policy: child.map(|(_, policy)| policy),
        beside: None,
    };
    reserve(pool, launch, open, how, prepare, preparation).await
}

async fn reserve(
    pool: &PgPool,
    launch: HerdrLaunch,
    open: Open,
    how: Reservation<'_>,
    prepare: impl FnOnce(&PreparedIncarnation, &HostedRecord) -> Result<HerdrLaunchCommand, String>,
    preparation: Option<ResumePreparation>,
) -> Result<Reserved, HerdrLaunchError> {
    let Open {
        launching,
        endpoint,
        fence,
        observed,
    } = open;
    let (identity, beside) = (how.identity, how.beside);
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
    .map_err(HerdrLaunchError::Prepare)?;
    #[cfg(not(unix))]
    let resume_start = None;
    let channel_id = planned
        .and_then(|plan| plan.owner.channel_id.parse().ok())
        .or(launch.channel_id);
    let (owner, child) = (launch.owner, launch.child);
    let incarnation = herdr_incarnation(
        &owner,
        channel_id,
        expected_native,
        launch.resume,
        launch.provider_root,
        (resume_start, preset_nonce, how.policy),
    )
    .map_err(HerdrLaunchError::Prepare)?;
    let command = prepare(&incarnation, &observed.record).map_err(HerdrLaunchError::Prepare)?;
    launch_command_eligible(&command.cwd, &command.command)
        .map_err(HerdrLaunchError::Ineligible)?;
    if let Some(operator) = preparation
        .as_ref()
        .and_then(|prep| prep.plan.operator.as_ref())
        && command.cwd.canonicalize().ok().as_deref() != Some(Path::new(&operator.target.cwd))
    {
        return Err(HerdrLaunchError::Ineligible(
            "operator resume worktree changed".into(),
        ));
    }
    let nonce = incarnation.context.execution_nonce.clone();
    let in_flight = unplaced::LaunchInFlight::begin(&nonce);
    let pending = prepared::pending(owner.clone(), &nonce, how.relay);
    let root = incarnation.context.provider_root.as_deref();
    let installed = match &preparation {
        Some(prep) if !(prep.recheck)(None) => Ok(HostedCasOutcome::Stale),
        Some(prep) => resume_plan::install_pg(
            pool,
            &observed,
            pending,
            &prep.plan,
            expected_native.ok_or_else(|| HerdrLaunchError::Prepare("no launch session".into()))?,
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
            return Err(HerdrLaunchError::Pending(
                "row changed since it was read".into(),
            ));
        }
        Err(error) => return Err(HerdrLaunchError::Pending(error)),
    }
    // The new execution is held until a reconcile admits it; an earlier admission ends here.
    crate::services::tui_prompt_dedupe::install_herdr_execution(&owner.logical_key, &nonce);
    let markers =
        record_host_marker(&owner.logical_key, how.host).map_err(HerdrLaunchError::Marker);
    // Hooks and binding events name an execution by its spawn nonce marker, as on tmux.
    #[cfg(unix)]
    let markers = markers.and_then(|()| {
        crate::services::tmux_common::spawn_markers::stamp_spawn_markers(
            &owner.logical_key,
            Some(&incarnation),
        )
        .map_err(|error| HerdrLaunchError::Marker(error.to_string()))
    });
    let markers = match markers {
        Ok(_) => {
            runtime_marker::clear_fresh(&owner, &nonce, &fence).map_err(HerdrLaunchError::Marker)
        }
        Err(error) => Err(error),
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
                HerdrLaunchError::NotSent(detail),
            )
            .await);
        }
    };
    if preparation.is_some() || child.is_some() {
        let (pool, owner, nonce) = (pool.clone(), owner.clone(), nonce.clone());
        let endpoint = endpoint.clone();
        checked.1 = Some(Box::new(move || {
            let current = tokio::runtime::Handle::current().block_on(async {
                if let Some(child) = &child {
                    let Ok(parent) = child.check(&owner, &endpoint) else { return false };
                    if let Some(beside) = &beside
                        && parent_execution(&pool, &owner, &endpoint, parent).await.as_ref() != Ok(beside) { return false; }
                }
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
        owner,
        endpoint,
        command,
        in_flight,
        checked,
        _launching: launching,
    })
}

async fn launch_as(
    pool: &PgPool,
    launch: HerdrLaunch,
    (identity, relay): (SessionIdentityKind, RecordedRelay),
    prepare: impl FnOnce(&PreparedIncarnation, &HostedRecord) -> Result<HerdrLaunchCommand, String>,
    host: Arc<dyn HerdrLaunchHost>,
    preparation: Option<ResumePreparation>,
) -> Result<HerdrLaunchOutcome, HerdrLaunchError> {
    let open = open(pool, &launch, (identity, &relay), preparation.as_ref()).await?;
    if let HostedRecord::Known(record) = &open.observed.record
        && let Some(location) = awaiting_evidence(record, &open.endpoint)
    {
        // A relay plan probes only its own execution; another's pane is left as it is.
        if relay_plan(&relay).is_some_and(|plan| plan.nonce() != record.execution_nonce) {
            return Err(HerdrLaunchError::Occupied(Some(record.state)));
        }
        let grant = host
            .grants()
            .load(&open.endpoint, &record.execution_nonce)
            .await
            .map_err(HerdrLaunchError::GrantUnavailable)?
            .ok_or_else(|| HerdrLaunchError::Prepare("pending grant missing".into()))?;
        let granted = grant
            .witness_for(&open.endpoint, &record.execution_nonce)
            .map_err(|why| HerdrLaunchError::Prepare(format!("{why:?}")))?
            .clone();
        let endpoint = open.endpoint.clone();
        let current = on_blocking_thread(&host, move |host| host.current_witness(&endpoint)).await;
        if current != Some(Ok(granted.clone())) {
            return Err(HerdrLaunchError::Prepare(
                "server_replaced: pending grant witness changed".into(),
            ));
        }
        host.remember_grant(grant);
        let witness = granted;
        drop(open.fence);
        let owner = (&launch.owner, identity);
        return probe_again(pool, owner, record, location, witness, &host).await;
    }
    vacant(&launch, &open.observed.record).await?;
    let create_permit = host
        .create_permit(&open.endpoint)
        .await
        .map_err(HerdrLaunchError::Prepare)?;
    let mut how = Reservation {
        host: HostKind::Herdr,
        identity,
        relay: &relay,
        policy: None,
        beside: None,
    };
    let mut placement = HerdrPlacement::Workspace;
    let recorded = relay_plan(&relay).is_some();
    if let Some((parent, policy)) = child_policy(&launch, &open.endpoint, recorded)? {
        let (owner, witness) = (&launch.owner, create_permit.witness());
        let beside = checked(pool, owner, &open.endpoint, &host, parent, witness)
            .await
            .map_err(HerdrLaunchError::Prepare)?;
        (placement, how.beside) = (beside.0, Some(beside.1));
        how.policy = Some(policy);
    }
    let Reserved {
        owner,
        endpoint,
        command,
        in_flight,
        checked,
        _launching,
    } = reserve(pool, launch, open, how, prepare, preparation).await?;
    let nonce = in_flight.nonce().to_owned();

    let prepared::Created {
        witness,
        created,
        sent_at,
    } = prepared::create(
        pool,
        (&owner, identity),
        &endpoint,
        (command, relay, placement),
        &host,
        create_permit,
        (&in_flight, checked),
    )
    .await?;
    let indeterminate = |detail: String| HerdrLaunchOutcome::Indeterminate {
        execution_nonce: nonce.clone(),
        detail,
    };
    let (pane_id, unconfirmed) = match created {
        Some(HerdrCreateOutcome::Created { pane_id }) if !pane_id.trim().is_empty() => {
            (pane_id, None)
        }
        Some(HerdrCreateOutcome::CreatedUnconfirmed { pane_id, detail })
            if !pane_id.trim().is_empty() =>
        {
            (pane_id, Some(detail))
        }
        Some(
            HerdrCreateOutcome::Created { .. } | HerdrCreateOutcome::CreatedUnconfirmed { .. },
        ) => {
            return Ok(indeterminate("create reply named no pane".into()));
        }
        Some(HerdrCreateOutcome::NotSent(detail)) => {
            let error = HerdrLaunchError::NotSent(detail);
            return Err(retire_unsent(pool, (&owner, identity), &nonce, error).await);
        }
        Some(HerdrCreateOutcome::CreatedWithoutCommand { pane_id, detail }) => {
            return Ok(indeterminate(format!("pane {pane_id}: {detail}")));
        }
        Some(HerdrCreateOutcome::Indeterminate(detail)) => return Ok(indeterminate(detail)),
        None => return Ok(indeterminate("create call did not return".into())),
    };
    let location = pane_location(&endpoint, pane_id);
    #[cfg(any(test, feature = "test-support"))]
    clear_epoch::test_support::before_projection(&owner);
    // The row is read again after the socket call: only this nonce's Pending takes the pane.
    let recorded = match load_row(pool, &owner, identity).await {
        Ok(current) => {
            record_pane_location_pg(pool, &current, &owner, &nonce, location.clone()).await
        }
        Err(error) => return Ok(indeterminate(format!("{error:?}"))),
    };
    if recorded != Ok(HostedCasOutcome::Written) {
        return Ok(indeterminate(format!(
            "pane {} not recorded: {recorded:?}",
            location.pane_id
        )));
    }
    // The pane is recorded where reconcile finds it; its unconfirmed command is never retried.
    if let Some(detail) = unconfirmed {
        return Ok(indeterminate(format!(
            "pane {}: {detail}",
            location.pane_id
        )));
    }
    let probe = EvidenceProbe {
        location: location.clone(),
        provider: owner.provider.clone(),
        execution_nonce: nonce.clone(),
        launched_at: sent_at,
        witness,
    };
    let evidence = record_evidence(pool, (&owner, identity), probe, &host).await;
    Ok(HerdrLaunchOutcome::Launched {
        execution_nonce: nonce,
        location,
        evidence,
    })
}

/// Retires this launch's own Pending, then its runtime hint, once no create left for it; a row that
/// moved on or names a pane is kept. Returns `error`, the failure that proved nothing was sent.
pub(crate) async fn retire_unsent(
    pool: &PgPool,
    (owner, kind): (&HostedOwner, SessionIdentityKind),
    nonce: &str,
    error: HerdrLaunchError,
) -> HerdrLaunchError {
    let retired = retire_own_pending_as(pool, (owner, kind), nonce, None, false, None).await;
    if retired != Ok(HostedCasOutcome::Written) {
        tracing::warn!(nonce, ?retired, ?error, "herdr launch: unsent Pending kept");
    } else if let Err(why) = runtime_marker::clear(owner, nonce).await {
        tracing::warn!(nonce, %why, "herdr launch: unsent retire kept its runtime hint");
    }
    error
}

/// Retires Pending `nonce` with no launch evidence whose recorded pane is `placed` (`None`: no
/// pane), by a CAS on the row read here.
pub async fn retire_own_pending(
    pool: &PgPool,
    owner: &HostedOwner,
    nonce: &str,
    placed: Option<&HostedLocation>,
) -> Result<HostedCasOutcome, String> {
    retire_own_pending_as(pool, (owner, CHANNEL_OWNER), nonce, placed, false, None).await
}

#[cfg(unix)]
pub(crate) fn relay_inactive(record: &HostedExecution) -> std::io::Result<bool> {
    let owner = &record.owner;
    crate::services::agy_acp::relay::launch::RelayLaunch::inactive(
        &owner.runtime_root,
        &record.execution_nonce,
        &owner.channel_id,
        &owner.owner_node,
        record.source_ref.initial_source.as_deref(),
    )
}

async fn retire_own_pending_as(
    pool: &PgPool,
    (owner, kind): (&HostedOwner, SessionIdentityKind),
    nonce: &str,
    placed: Option<&HostedLocation>,
    require_relay_inactive: bool,
    expected_pending: Option<&HostedExecution>,
) -> Result<HostedCasOutcome, String> {
    let current = load_row(pool, owner, kind)
        .await
        .map_err(|row| format!("{row:?}"))?;
    match &current.record {
        HostedRecord::Known(record)
            if record.state == HostedState::Pending
                && record.execution_nonce == nonce
                && record.location.as_ref() == placed
                && record.expected.is_none()
                && expected_pending.is_none_or(|expected| *expected == **record) =>
        {
            if require_relay_inactive && owner.provider == "antigravity" {
                #[cfg(unix)]
                {
                    let record = record.clone();
                    if !tokio::task::spawn_blocking(move || {
                        relay_inactive(&record).unwrap_or(false)
                    })
                    .await
                    .unwrap_or(false)
                    {
                        return Err("recorded relay is not proven inactive".into());
                    }
                }
                #[cfg(not(unix))]
                return Err("recorded relay inactivity is unsupported".into());
            }
            retire_pg(pool, &current, owner, nonce)
                .await
                .map_err(|e| format!("{e:?}"))
        }
        _ => Err("the row is no longer this launch's Pending".into()),
    }
}

/// The pane of a Pending that has one on this endpoint but no evidence: its provider was
/// not confirmed when it was launched.
fn awaiting_evidence<'a>(
    record: &'a HostedExecution,
    endpoint: &HerdrLaunchEndpoint,
) -> Option<&'a HostedLocation> {
    let location = record.location.as_ref()?;
    let here = (&location.execution_node, &location.endpoint_config_key)
        == (&endpoint.execution_node, &endpoint.config_key)
        && (&location.socket_addr, &location.named_session)
            == (&endpoint.socket_addr, &endpoint.herdr_session);
    (record.state == HostedState::Pending && record.expected.is_none() && here).then_some(location)
}

/// Probes the recorded pane under the selected policy's exact witness. No process that started
/// before the execution's binding context existed can carry its nonce.
async fn probe_again(
    pool: &PgPool,
    (owner, kind): (&HostedOwner, SessionIdentityKind),
    record: &HostedExecution,
    location: &HostedLocation,
    witness: ServerWitness,
    host: &Arc<dyn HerdrLaunchHost>,
) -> Result<HerdrLaunchOutcome, HerdrLaunchError> {
    let nonce = record.execution_nonce.clone();
    let context = execution_context(&owner.provider, &nonce)
        .map_err(|detail| HerdrLaunchError::Evidence(EvidenceGap::OtherNonce(detail)))?;
    let probe = EvidenceProbe {
        location: location.clone(),
        provider: owner.provider.clone(),
        execution_nonce: nonce.clone(),
        launched_at: context.created_at.into(),
        witness,
    };
    record_evidence(pool, (owner, kind), probe, host)
        .await
        .map_err(HerdrLaunchError::Evidence)?;
    Ok(HerdrLaunchOutcome::Launched {
        execution_nonce: nonce,
        location: location.clone(),
        evidence: Ok(()),
    })
}

/// Stores the probed evidence on this nonce's Pending; a stored value that differs is left
/// in place.
async fn record_evidence(
    pool: &PgPool,
    (owner, kind): (&HostedOwner, SessionIdentityKind),
    probe: EvidenceProbe,
    host: &Arc<dyn HerdrLaunchHost>,
) -> Result<(), EvidenceGap> {
    let (nonce, location) = (probe.execution_nonce.clone(), probe.location.clone());
    let probed = on_blocking_thread(host, move |host| host.launch_evidence(&probe)).await;
    let expected =
        probed.unwrap_or_else(|| Err(EvidenceGap::ReadFailed("probe panicked".into())))?;
    let not_recorded = |detail: String| EvidenceGap::NotRecorded(detail);
    let current = load_row(pool, owner, kind)
        .await
        .map_err(|error| not_recorded(format!("{error:?}")))?;
    match record_launch_evidence_pg(pool, &current, owner, &nonce, location, expected).await {
        Ok(HostedCasOutcome::Written) => Ok(()),
        other => Err(not_recorded(format!("{other:?}"))),
    }
}

/// `None` when the call panicked: the request may already have reached the server.
async fn on_blocking_thread<R: Send + 'static>(
    host: &Arc<dyn HerdrLaunchHost>,
    call: impl FnOnce(&dyn HerdrLaunchHost) -> R + Send + 'static,
) -> Option<R> {
    let host = Arc::clone(host);
    tokio::task::spawn_blocking(move || call(host.as_ref()))
        .await
        .ok()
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
) -> Result<HostedObservation, HerdrLaunchError> {
    match lookup_row(pool, owner, kind).await {
        HostedLookup::Found(observed) => Ok(observed),
        other => Err(HerdrLaunchError::Row(format!("{other:?}"))),
    }
}

fn herdr_incarnation(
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

fn record_host_marker(logical_key: &str, host: HostKind) -> Result<(), String> {
    let path = session_host::session_temp_path(logical_key, HOST_KIND_TEMP_EXT);
    std::fs::write(&path, host.as_str()).map_err(|error| format!("{path}: {error}"))
}

#[cfg(any(test, feature = "test-support"))]
#[cfg(unix)]
#[path = "herdr_launch/retired_hold/tests.rs"]
pub mod retired_durability_tests;
pub async fn parent_execution(
    pool: &PgPool,
    owner: &HostedOwner,
    endpoint: &HerdrLaunchEndpoint,
    parent: u64,
) -> Result<Option<HostedExecution>, String> {
    verify_parent(owner, endpoint, parent)?;
    let mut expected = owner.clone();
    expected.channel_id = parent.to_string();
    let row = match lookup_row(pool, &expected, CHANNEL_OWNER).await {
        HostedLookup::Missing => return Ok(None),
        HostedLookup::Found(row) => row,
        other => return Err(format!("parent observation failed: {other:?}")),
    };
    if matches!(row.record, HostedRecord::Legacy) {
        return Ok(None);
    }
    let key = row
        .session_key()
        .and_then(crate::domain::session_identity::SessionIdentity::parse)
        .ok_or("parent key missing")?;
    expected.logical_key = key.tmux_name;
    let HostedRecord::Known(record) = row.record else {
        return Err("parent execution unknown".into());
    };
    if key.token_hash.as_ref() != Some(&owner.discord_token_hash)
        || key.provider_from_key.as_ref() != Some(&owner.provider)
        || expected.logical_key == owner.logical_key
        || record.owner != expected
        || record
            .location
            .as_ref()
            .is_some_and(|at| *at != pane_location(endpoint, at.pane_id.clone()))
    {
        return Err("parent owner or endpoint mismatch".into());
    }
    match record.state {
        HostedState::Retired => Ok(None),
        HostedState::Pending | HostedState::Bound
            if record
                .location
                .as_ref()
                .is_none_or(|at| at.pane_id.trim().is_empty()) =>
        {
            Ok(None)
        }
        HostedState::Bound if record.expected.is_some() => Ok(Some(*record)),
        _ => Err("parent execution not verified".into()),
    }
}

async fn checked(
    pool: &PgPool,
    owner: &HostedOwner,
    endpoint: &HerdrLaunchEndpoint,
    host: &Arc<dyn HerdrLaunchHost>,
    parent: u64,
    witness: &ServerWitness,
) -> Result<(HerdrPlacement, Option<HostedExecution>), String> {
    let Some(record) = parent_execution(pool, owner, endpoint, parent).await? else {
        return Ok((HerdrPlacement::Workspace, None));
    };
    let parent_pane_id = record
        .location
        .as_ref()
        .ok_or("parent pane missing")?
        .pane_id
        .clone();
    let expected = record.expected.as_ref().ok_or("missing parent identity")?;
    let parent = policy::ParentExecutionIdentity {
        pane: parent_pane_id,
        provider: expected.binding_provider.clone(),
        nonce: expected.binding_nonce.clone(),
        root: (expected.root.pid, expected.root.start.clone()),
        process: (
            expected.provider_process.pid,
            expected.provider_process.start.clone(),
        ),
    };
    let (at, peer, pane) = (endpoint.clone(), witness.clone(), parent.clone());
    let workspace_id =
        on_blocking_thread(host, move |host| host.parent_workspace(&at, &pane, &peer))
            .await
            .ok_or("parent workspace read panicked")??;
    let placement = match workspace_id {
        Some(workspace_id) => HerdrPlacement::ParentTab {
            workspace_id,
            parent,
        },
        None => HerdrPlacement::Workspace,
    };
    Ok((placement, Some(record)))
}

fn pane_location(endpoint: &HerdrLaunchEndpoint, pane_id: String) -> HostedLocation {
    HostedLocation {
        host: HostKind::Herdr.as_str().to_string(),
        execution_node: endpoint.execution_node.clone(),
        endpoint_config_key: endpoint.config_key.clone(),
        socket_addr: endpoint.socket_addr.clone(),
        named_session: endpoint.herdr_session.clone(),
        pane_id,
    }
}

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
    endpoint: &HerdrLaunchEndpoint,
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
    /// `unsent`: the caller read that no input went to retired `record`.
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
    endpoint: HerdrLaunchEndpoint,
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
        endpoint: &HerdrLaunchEndpoint,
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
        endpoint: &HerdrLaunchEndpoint,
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
    endpoint: &HerdrLaunchEndpoint,
    row: Option<&HostedRecord>,
    fresh: bool,
    error: &str,
) -> Result<(), String> {
    if let Some(plan) = child {
        plan.check(owner, endpoint)?;
        if !fresh || !plan.admits(row.unwrap_or(&HostedRecord::Legacy)) {
            return Err(error.into());
        }
    }
    Ok(())
}
