#[cfg(windows)]
use crate::services::agy_acp::relay::launch::agy_process_ended;
#[cfg(unix)]
use crate::services::session_host::agy_process_ended;
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::{Journal, LiveReplay, LiveTransport, Plan, TurnLease, translate::Translations};
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedCasOutcome, HostedExecution, HostedLookup, HostedLookupKey, HostedObservation,
    HostedOwner, HostedRecord, HostedState, bind_pg, load_hosted_execution_pg, retire_pg,
};
use crate::domain::provider_error::FailureCause;
use crate::services::agy_acp::ProviderTurnRequest;
pub use crate::services::agy_acp::relay::launch::PromptFailure as ProduceFailure;
use crate::services::agy_acp::{
    self,
    plan::{Driver, ExecutionPlan, RecordedStdio},
    relay::{
        launch::{RecordedObserver, RecordedRequest, RelayLaunch, prompt_recorded},
        output::RecordedPrompt,
    },
};
use crate::services::cluster::intake_router_hook::owner_record::output::Origin;
use crate::services::discord::runtime_store::usage_footer;
use crate::services::herdr_launch::unplaced;
#[cfg(unix)]
use crate::services::herdr_launch::{
    self, HerdrLaunch, HerdrLaunchCommand, HerdrLaunchEndpoint, HerdrLaunchHost,
    HerdrLaunchOutcome, OwnerPort,
    unplaced::{Resolution, Unplaced},
};
use crate::services::provider::ProviderKind;
use crate::services::provider_auth_profile::{DEFAULT_PROFILE_ID, ProviderAuthOverlay};
use crate::services::provider_cli::ProviderExecutionContext;
#[cfg(unix)]
use crate::services::session_host::{
    herdr::contract::{FrameWrite, HerdrTransportError, WriteAdmission},
    herdr_endpoints,
};
#[cfg(unix)]
use crate::services::termination_audit::host_terminate::herdr_terminate::{
    HerdrTerminateResult, terminate_placed_recovery_once,
};
use crate::services::tui_o::{ownership::OwnershipGate, writer::DeliveryLease};
#[cfg(unix)]
use crate::services::tui_prompt_dedupe::binding_context::execution_context;
use crate::services::turn_host::{self, TurnHost};
use crate::services::turn_summary_line::quota::Quota;

pub struct Placement {
    pub(super) execution: ExecutionPlan,
    pub(super) launch: Arc<RelayLaunch>,
    pub(super) host: LaunchHost,
    pub(super) selector: Option<String>,
    pub(super) reattach: bool,
}

impl Placement {
    #[cfg(all(unix, any(test, feature = "test-support")))]
    pub fn for_test(launch: Arc<RelayLaunch>, host: Arc<dyn HerdrLaunchHost>) -> Self {
        Self {
            execution: ExecutionPlan::select(true, true, Some(launch.plan().clone())),
            launch,
            host,
            selector: None,
            reattach: false,
        }
    }

    pub fn resumes(&self) -> bool {
        self.selector.is_some()
    }

    pub fn nonce(&self) -> Uuid {
        self.launch.plan().execution_nonce
    }
}

pub(super) fn lookup(owner: &HostedOwner, kind: SessionIdentityKind) -> HostedLookupKey<'_> {
    HostedLookupKey::Canonical {
        provider: &owner.provider,
        identity: CanonicalSessionIdentity {
            kind,
            discord_token_hash: &owner.discord_token_hash,
            channel_id: &owner.channel_id,
        },
    }
}

enum Resident {
    Same,
    Ended,
    Unknown,
}

fn resident_spec(record: &HostedExecution) -> Option<agy_acp::relay::launch::Spec> {
    let owner = &record.owner;
    RelayLaunch::owned_spec(
        (
            &owner.runtime_root,
            &record.execution_nonce,
            &owner.owner_node,
        ),
        record.source_ref.initial_source.as_deref(),
        &owner.channel_id,
    )
    .ok()
    .flatten()
}

pub fn recorded_conversation(record: &HostedExecution) -> Option<(String, String)> {
    resident_spec(record)?.conversation()
}

pub fn can_reattach(
    root: &Path,
    channel: u64,
    execution: Uuid,
    setup_only: bool,
    record: &HostedExecution,
) -> bool {
    super::recovery::execution_complete(root, channel, execution, setup_only, || {
        resident_spec(record).is_some_and(|spec| spec.unadmitted_before_prompt())
    })
}

#[cfg(windows)]
fn resident(execution: &HostedExecution) -> Resident {
    match RelayLaunch::runs(execution, std::time::Duration::ZERO) {
        Ok(Some(true)) if execution.location.is_none() => Resident::Same,
        Ok(Some(false)) => Resident::Ended,
        _ => Resident::Unknown,
    }
}

#[cfg(unix)]
fn resident(execution: &HostedExecution) -> Resident {
    use crate::services::session_host::{HostRecovery, SocketHerdrReader, recover};
    if SocketHerdrReader::of(execution)
        .is_some_and(|reader| recover(execution, &reader) == HostRecovery::SameExecution)
    {
        Resident::Same
    } else if agy_process_ended(execution) {
        Resident::Ended
    } else {
        Resident::Unknown
    }
}

#[cfg(unix)]
pub(super) type LaunchHost = Arc<dyn HerdrLaunchHost>;
#[cfg(windows)]
pub(super) type LaunchHost = ();
#[cfg(unix)]
pub(super) type Local = (HerdrLaunchEndpoint, LaunchHost);
#[cfg(windows)]
pub(super) type Local = ();
#[cfg(unix)]
type Port = OwnerPort;
#[cfg(windows)]
type Port = ();

#[cfg(unix)]
fn placed_here(record: &HostedExecution, (endpoint, _): &Local) -> bool {
    record.location.is_none() || on_endpoint(record, endpoint)
}

#[cfg(windows)]
fn placed_here(record: &HostedExecution, (): &Local) -> bool {
    record.location.is_none()
}

#[cfg(unix)]
fn bound_here(record: &HostedExecution, (endpoint, _): &Local) -> bool {
    on_endpoint(record, endpoint)
}

#[cfg(windows)]
fn bound_here(record: &HostedExecution, (): &Local) -> bool {
    record.location.is_none()
}

#[cfg(unix)]
fn on_endpoint(record: &HostedExecution, endpoint: &HerdrLaunchEndpoint) -> bool {
    record.location.as_ref().is_some_and(|at| {
        at.execution_node == endpoint.execution_node
            && at.endpoint_config_key == endpoint.config_key
            && at.socket_addr == endpoint.socket_addr
            && at.named_session == endpoint.herdr_session
    })
}

#[cfg(unix)]
fn close_admission(gate: Arc<OwnershipGate>, epoch: u64) -> Arc<WriteAdmission> {
    Arc::new(move |write: FrameWrite<'_>| {
        gate.admit(|current| (current == epoch).then(write))
            .flatten()
            .ok_or_else(|| HerdrTransportError::NotSent("agy Pending lost authority".into()))?
    })
}

#[cfg(unix)]
fn placed_ended(record: &HostedExecution, admission: Arc<WriteAdmission>) -> Result<bool, String> {
    let owner = &record.owner;
    let context = execution_context(&owner.provider, &record.execution_nonce)?;
    if context.tmux_session != owner.logical_key
        || context.channel_id != owner.channel_id.parse().ok()
        || context.owner_runtime_root != owner.runtime_root
        || !herdr_launch::relay_inactive(record).map_err(problem)?
    {
        return Ok(false);
    }
    let target = herdr_endpoints()
        .placed_pending_target(record)
        .ok_or("agy placed Pending endpoint unavailable")?;
    let created = context.created_at.into();
    if let Some(warrant) = target.observe(created)? {
        let fence = target.fence().map_err(problem)?;
        let closed = terminate_placed_recovery_once(warrant.recovery(admission), &fence);
        match closed {
            HerdrTerminateResult::Acknowledged => {
                target.confirm_recovery_end(created)?;
            }
            HerdrTerminateResult::Indeterminate(_) => {
                if target.observe(created)?.is_some() {
                    return Ok(false);
                }
            }
            other => {
                fence.reopen();
                return Err(problem(other));
            }
        }
    }
    herdr_launch::relay_inactive(record).map_err(problem)
}

pub(super) type PendingAdmission<'a> = (
    unplaced::BorrowedLease<'a>,
    (&'a Arc<OwnershipGate>, u64),
    Port,
);

pub(super) async fn available(
    pool: &PgPool,
    owner: &HostedOwner,
    local: &Local,
    (transition, (gate, epoch), owner_port): PendingAdmission<'_>,
    expected: Option<&HostedExecution>,
) -> Result<HostedObservation, String> {
    let resolve = async {
        let HostedLookup::Found(current) =
            load_hosted_execution_pg(pool, lookup(owner, SessionIdentityKind::DiscordChannel))
                .await
        else {
            return Err("agy canonical recorded session unavailable".into());
        };
        let HostedRecord::Known(record) = &current.record else {
            return Ok(current);
        };
        if expected.is_some_and(|expected| *expected != **record) {
            return Err("agy boot Pending execution changed".into());
        }
        if record.owner != *owner || !transition.covers(owner) {
            return Err("agy recorded execution still holds its channel".into());
        }
        if record.state != HostedState::Pending {
            return Ok(current);
        }
        if record.source_ref.initial_source.is_none()
            || !placed_here(record, local)
            || unplaced::launch_in_flight(&record.execution_nonce)
        {
            return Err("agy pending launch is unverified".into());
        }
        #[cfg(windows)]
        let () = owner_port;
        #[cfg(windows)]
        let ended = {
            let pending = record.clone();
            tokio::task::spawn_blocking(move || {
                RelayLaunch::runs(&pending, unplaced::quiet()).map(|runs| runs == Some(false))
            })
            .await
            .map_err(problem)?
            .map_err(problem)?
        };
        #[cfg(unix)]
        let close = close_admission(Arc::clone(gate), epoch);
        #[cfg(unix)]
        if record.location.is_none() {
            let (endpoint, host) = (&local.0, local.1.clone());
            let target = Unplaced {
                pool,
                owner,
                nonce: &record.execution_nonce,
                endpoint,
                host,
                quiet: unplaced::quiet(),
                close_unrecorded: owner_port.close_unrecorded,
            };
            return match unplaced::resolve_leased(transition, &target, Some(close), expected).await
            {
                Resolution::Retired => retired_row(pool, record).await,
                Resolution::Adopted => Err("agy adopted execution still holds its channel".into()),
                Resolution::Held(reason) => Err(reason),
            };
        }
        #[cfg(unix)]
        let pending = record.clone();
        #[cfg(unix)]
        let ended = tokio::task::spawn_blocking(move || {
            if pending.expected.is_some() {
                Ok(matches!(resident(&pending), Resident::Ended))
            } else {
                placed_ended(&pending, close)
            }
        })
        .await
        .map_err(problem)??;
        if !ended {
            return Err("agy recorded execution still holds its channel".into());
        }
        retire(pool, &current, record).await
    };
    super::guarded(gate, epoch, resolve, || Ok(()))
        .await
        .map_err(problem)?
}

#[cfg(unix)]
pub(super) type BootHost = (unplaced::OwnedLease, (OwnerPort, Arc<dyn HerdrLaunchHost>));
#[cfg(windows)]
pub(super) type BootHost = (unplaced::OwnedLease, Port);

pub(super) async fn retire_unadmitted_pending(
    pool: &PgPool,
    record: HostedExecution,
    (gate, epoch): (&Arc<OwnershipGate>, u64),
    (transition, port): BootHost,
) -> Result<bool, String> {
    let channel = record
        .owner
        .channel_id
        .parse()
        .map_err(|_| "agy Pending destination is invalid")?;
    let target = crate::services::tui_o::cutover::boot_snapshot()
        .and_then(|boot| boot.agy_target(channel))
        .ok_or("agy Pending destination is not authorized")?;
    #[cfg(unix)]
    let (port, local) = {
        let (port, host) = port;
        let endpoint = turn_host::recorded_endpoint(channel, target.logical_channel())
            .ok_or("agy Pending endpoint is not local")?;
        (port, (endpoint, host))
    };
    #[cfg(windows)]
    let local = local_host(channel, target.logical_channel())?;
    let resolved = available(
        pool,
        &record.owner,
        &local,
        (&transition, (gate, epoch), port),
        Some(&record),
    )
    .await?;
    Ok(matches!(resolved.record, HostedRecord::Known(next)
        if next.state == HostedState::Retired
            && next.execution_nonce == record.execution_nonce
            && next.owner == record.owner))
}

#[cfg(unix)]
fn local_host(channel: u64, logical_channel: u64) -> Result<Local, &'static str> {
    let endpoint = turn_host::recorded_endpoint(channel, logical_channel)
        .ok_or("agy recorded endpoint is not local")?;
    let host = crate::services::claude::herdr_turn::boot_launch_host()
        .ok_or("agy recorded launch host is unavailable")?;
    Ok((endpoint, host))
}

#[cfg(windows)]
fn local_host(channel: u64, logical_channel: u64) -> Result<Local, &'static str> {
    turn_host::recorded_local(channel, logical_channel)
        .then_some(())
        .ok_or("agy recorded relay is not local")
}

async fn retire(
    pool: &PgPool,
    current: &HostedObservation,
    record: &HostedExecution,
) -> Result<HostedObservation, String> {
    let (owner, nonce) = (&record.owner, &record.execution_nonce);
    if retire_pg(pool, current, owner, nonce)
        .await
        .map_err(problem)?
        != HostedCasOutcome::Written
    {
        return Err("agy ended execution changed before retirement".into());
    }
    retired_row(pool, record).await
}

async fn retired_row(pool: &PgPool, record: &HostedExecution) -> Result<HostedObservation, String> {
    let (owner, nonce) = (&record.owner, &record.execution_nonce);
    crate::services::tui_prompt_dedupe::withhold_herdr_execution(&owner.logical_key, Some(nonce));
    match load_hosted_execution_pg(pool, lookup(owner, SessionIdentityKind::DiscordChannel)).await {
        HostedLookup::Found(row)
            if matches!(&row.record, HostedRecord::Known(next)
            if next.owner == *owner && next.state == HostedState::Retired && next.execution_nonce == *nonce) =>
        {
            Ok(row)
        }
        _ => Err("agy retired execution changed before approval".into()),
    }
}

pub(super) async fn inspect_bound(
    pool: &PgPool,
    current: &HostedObservation,
    launch: &RelayLaunch,
    selector: Option<&str>,
) -> Result<Option<HostedObservation>, ProduceFailure> {
    match launch.inspect_resident_setup(selector).await {
        Ok(()) => Ok(None),
        Err(ProduceFailure::Unsent(reason))
            if matches!(reason.as_str(), "relay_ended" | "socket_unavailable") =>
        {
            let HostedRecord::Known(record) = &current.record else {
                return Err(reason.into());
            };
            let expected = record.clone();
            if !tokio::task::spawn_blocking(move || agy_process_ended(&expected))
                .await
                .map_err(problem)?
            {
                return Err(reason.into());
            }
            retire(pool, current, record)
                .await
                .map(Some)
                .map_err(Into::into)
        }
        Err(reason) => Err(reason),
    }
}

pub async fn recorded_resume_selector(
    pool: &PgPool,
    (root, token_hash): (&Path, &str),
    (channel, session_key): (u64, Option<&str>),
) -> Option<String> {
    let owner = turn_host::expected_owner(&ProviderKind::Antigravity, channel, session_key)
        .filter(|owner| {
            owner.discord_token_hash == token_hash && Path::new(&owner.runtime_root) == root
        })?;
    let HostedLookup::Found(current) =
        load_hosted_execution_pg(pool, lookup(&owner, SessionIdentityKind::DiscordChannel)).await
    else {
        return None;
    };
    if !matches!(&current.record, HostedRecord::Known(record) if record.owner == owner && record.source_ref.initial_source.is_some())
    {
        return None;
    }
    current
        .provider_session_ids(pool)
        .await
        .ok()??
        .raw_provider_session_id
        .filter(|id| agy_acp::session_files::is_native_session_id(id))
}

pub async fn prepare_recorded(
    root: &Path,
    pool: &PgPool,
    (channel, logical_channel): (u64, u64),
    (session_key, token_hash): (&str, &str),
    request: &ProviderTurnRequest,
    context: ProviderExecutionContext,
    admission: PendingAdmission<'_>,
) -> Result<(Placement, TurnHost), ProduceFailure> {
    let provider = ProviderKind::Antigravity;
    if request.provider != provider {
        return Err("agy recorded placement has another provider".into());
    }
    let owner = turn_host::expected_owner(&provider, channel, Some(session_key))
        .filter(|owner| {
            owner.discord_token_hash == token_hash && Path::new(&owner.runtime_root) == root
        })
        .ok_or("agy recorded owner is unavailable")?;
    let local = local_host(channel, logical_channel)?;
    let identity = SessionIdentityKind::DiscordChannel;
    let mut current = available(pool, &owner, &local, admission, None).await?;
    let mut execution_nonce = Uuid::new_v4();
    let mut source = None;
    let mut selector = None;
    if let HostedRecord::Known(record) = &current.record {
        if record.source_ref.initial_source.is_some() {
            selector = current
                .provider_session_ids(pool)
                .await?
                .and_then(|row| row.raw_provider_session_id);
        }
        if record.state == HostedState::Bound {
            let nonce = Uuid::parse_str(&record.execution_nonce).map_err(problem)?;
            if !bound_here(record, &local)
                || !can_reattach(root, channel, nonce, selector.is_none(), record)
            {
                return Err("agy recorded execution is still unsettled".into());
            }
            let expected = record.clone();
            match tokio::task::spawn_blocking(move || resident(&expected))
                .await
                .map_err(problem)?
            {
                Resident::Same => {
                    execution_nonce = nonce;
                    source = Some(
                        record
                            .source_ref
                            .initial_source
                            .clone()
                            .ok_or("agy relay source is missing")?,
                    );
                }
                Resident::Ended => {
                    if let Some(spec) = resident_spec(record) {
                        spec.report_ended(selector.as_deref());
                    }
                    current = retire(pool, &current, record).await?;
                }
                Resident::Unknown => {
                    return Err("agy recorded server or process is unverified".into());
                }
            }
        }
    } else if !matches!(current.record, HostedRecord::Legacy) {
        return Err("agy recorded session is unreadable".into());
    }
    if selector
        .as_deref()
        .is_some_and(|selector| !agy_acp::session_files::is_native_session_id(selector))
    {
        return Err("agy recorded resume selector is invalid".into());
    }

    #[cfg(unix)]
    let (endpoint, host) = local;
    #[cfg(windows)]
    let host = local;
    #[cfg(unix)]
    let witness = {
        let (check, target) = (host.clone(), endpoint.clone());
        tokio::task::spawn_blocking(move || check.current_witness(&target))
            .await
            .map_err(problem)??
    };
    let root = root.join("ar");
    let launch_request = request.clone();
    let provider_launch = tokio::task::spawn_blocking(move || {
        crate::services::platform::with_provider_execution_context(context, || {
            agy_acp::installed(&launch_request, channel)
        })
    })
    .await
    .map_err(problem)?
    .map_err(|error| {
        tracing::warn!(channel, ?error, "agy CLI setup failed");
        "cli_launch_failed"
    })?;
    let mut place = RecordedStdio {
        logical_channel,
        #[cfg(unix)]
        endpoint,
        owner,
        identity,
        execution_nonce,
        #[cfg(unix)]
        witness,
    };
    let mut resident_launch = None;
    if let Some(source) = source {
        let launch = RelayLaunch::reopen(&root, place.clone(), &source, &provider_launch)
            .map_err(problem)?;
        if let Some(retired) = inspect_bound(pool, &current, &launch, selector.as_deref()).await? {
            current = retired;
            place.execution_nonce = Uuid::new_v4();
        } else {
            resident_launch = Some(launch)
        }
    }
    let enabled = agy_acp::ENABLED.load(std::sync::atomic::Ordering::Relaxed);
    let execution =
        ExecutionPlan::select(enabled, request.provider == provider, Some(place.clone()));
    if execution.recorded.is_none() {
        return Err("agy recorded execution is not enabled".into());
    }
    #[cfg(unix)]
    let approved = turn_host::for_planned_turn(
        Some(pool),
        &execution,
        &provider,
        channel,
        Some(session_key),
    )
    .await;
    #[cfg(unix)]
    let approved_row = match &approved {
        TurnHost::Hosted(plan) => plan.row.as_ref(),
        _ => None,
    };
    #[cfg(windows)]
    let (approved, observed) = (
        TurnHost::NonTerminal,
        load_hosted_execution_pg(pool, lookup(&place.owner, identity)).await,
    );
    #[cfg(windows)]
    let approved_row = match &observed {
        HostedLookup::Found(row) => Some(row),
        _ => None,
    };
    if approved_row != Some(&current) {
        return Err("agy recorded placement changed before approval".into());
    }
    let reattach = resident_launch.is_some();
    let launch = match resident_launch {
        Some(launch) => launch,
        None => tokio::task::spawn_blocking(move || {
            let entry = std::env::current_exe().map_err(problem)?;
            #[cfg(unix)]
            let config_id = place.endpoint.config_key.clone();
            #[cfg(windows)]
            let config_id = place.owner.owner_node.clone();
            RelayLaunch::prepare(&root, place, &provider_launch, config_id, &entry).map_err(problem)
        })
        .await
        .map_err(problem)??,
    };
    Ok((
        Placement {
            execution,
            launch: Arc::new(launch),
            host,
            selector,
            reattach,
        },
        approved,
    ))
}

pub type PromptHandedOff<'a> = Box<dyn FnOnce() + Send + Sync + 'a>;

impl ProviderTurnRequest {
    pub fn for_discord_turn(
        prompt: String,
        system_prompt: Option<String>,
        tool_policy: agy_acp::ToolPolicy,
        (model, effort, compact_percent): (Option<String>, Option<String>, Option<u64>),
        working_directory: std::path::PathBuf,
        timeout: std::time::Duration,
        channel_id: Option<u64>,
    ) -> Result<Self, String> {
        let provider = ProviderKind::Antigravity;
        let auth_overlay =
            crate::services::discord::org_schema::spawn_auth_overlay(provider.clone(), channel_id)
                .map_err(|error| format!("provider auth profile resolution failed: {error}"))?;
        Ok(Self {
            provider,
            prompt,
            system_prompt,
            tool_policy,
            model,
            effort,
            compact_percent,
            working_directory,
            timeout,
            auth_overlay,
        })
    }
}

pub struct ApprovedTurn<'a> {
    pub heartbeat_interval: std::time::Duration,
    pub handoff: Option<PromptHandedOff<'a>>,
    pub placement: Placement,
    pub cancel: Option<Arc<crate::services::provider::CancelToken>>,
    pub request: &'a ProviderTurnRequest,
    pub pool: &'a PgPool,
    pub root: &'a Path,
    pub gate: &'a OwnershipGate,
    pub epoch: NonZeroU64,
    pub lease: TurnLease,
    pub origin: Option<&'a Origin>,
    pub inputs: &'a [String],
    pub transcript: &'a super::TranscriptSource,
}

pub async fn produce_recorded<'a>(
    turn: ApprovedTurn<'a>,
    port: &impl LiveTransport,
    delivery: &impl DeliveryLease,
) -> Result<(Plan, LiveReplay<'a>), ProduceFailure> {
    let plan = turn.placement.launch.plan();
    if turn.placement.execution.driver != Driver::Acp
        || turn.placement.execution.recorded.as_ref() != Some(plan)
        || plan.owner.channel_id != turn.lease.key.destination.to_string()
    {
        return Err(ProduceFailure::Unsent(
            "agy recorded execution was not approved".into(),
        ));
    }
    let source = (plan.execution_nonce, turn.inputs, Some(turn.transcript));
    let reserve = || Journal::live_recorded(turn.root, turn.lease, source, turn.origin, true);
    let mut live = LiveReplay::start(
        (turn.gate, turn.epoch.get()),
        (turn.lease, plan.execution_nonce),
        (turn.origin, turn.cancel.as_deref()),
        reserve,
    )
    .map_err(problem)?;
    let channel = turn.lease.key.destination.get();
    let cancel = turn.cancel.clone();
    let failure = match launch_and_prompt(turn, port, delivery, &mut live).await {
        Ok(plan) => return Ok((plan, live)),
        Err(failure) => failure,
    };
    let cause = match &failure {
        ProduceFailure::Unsent(reason) if crate::services::agy_acp::login_required(reason) => {
            FailureCause::Authentication
        }
        _ => FailureCause::Other,
    };
    let retry = match &failure {
        ProduceFailure::TimerWoken => true,
        ProduceFailure::Unsent(reason) => matches!(
            reason.as_str(),
            "relay_ended"
                | "socket_unavailable"
                | "pending_rpc"
                | "activity_not_quiet"
                | "session_mismatch"
                | "setup_incomplete"
                | "cli_launch_failed"
                | "agy recorded turn awaits custody recovery"
        ),
        ProduceFailure::Held(_) => return Err(failure),
    };
    if retry && !crate::services::provider::cancel_requested(cancel.as_deref()) {
        live.discard_unsent().map_err(problem)?;
        return Err(failure);
    }
    tracing::warn!(channel, ?failure, "agy recorded prompt failed before send");
    let plan = live
        .seal_unsent(cause)
        .map_err(|error| ProduceFailure::Unsent(problem(error)))?;
    Ok((plan, live))
}

#[cfg(windows)]
pub(super) async fn launch_bound(
    pool: &PgPool,
    _channel: u64,
    relay: &Arc<RelayLaunch>,
    (): LaunchHost,
    gate: &OwnershipGate,
    epoch: u64,
) -> Result<(), String> {
    use crate::db::dispatched_sessions::hosted_execution::{SourceRef, install_pending_pg};
    let plan = relay.plan();
    let (owner, nonce) = (&plan.owner, plan.nonce());
    let _in_flight = unplaced::LaunchInFlight::begin(&nonce);
    let row =
        async |missing: &str| match load_hosted_execution_pg(pool, lookup(owner, plan.identity))
            .await
        {
            HostedLookup::Found(row) => Ok(row),
            _ => Err(missing.to_owned()),
        };
    let bind = async {
        let source_ref = SourceRef {
            runtime_root: owner.runtime_root.clone(),
            channel: owner.channel_id.clone(),
            provider: owner.provider.clone(),
            logical_key: owner.logical_key.clone(),
            execution_nonce: nonce.clone(),
            initial_source: relay.cancel_source(),
            baseline_event_seq: None,
        };
        let pending = HostedExecution::pending(owner.clone(), nonce.clone(), source_ref);
        let vacant = row("agy recorded channel row disappeared").await?;
        if install_pending_pg(pool, &vacant, pending)
            .await
            .map_err(problem)?
            != HostedCasOutcome::Written
        {
            return Err("agy recorded channel changed before launch".to_owned());
        }
        if let Err(error) = relay.start() {
            let unsent = row("agy unsent relay row disappeared").await?;
            retire_pg(pool, &unsent, owner, &nonce)
                .await
                .map_err(problem)?;
            return Err(problem(error));
        }
        drop(
            relay
                .attach(std::time::Duration::from_secs(10))
                .await
                .map_err(problem)?,
        );
        let pending = row("agy recorded execution binding disappeared").await?;
        if bind_pg(pool, &pending, owner, &nonce)
            .await
            .map_err(problem)?
            != HostedCasOutcome::Written
        {
            return Err("agy recorded execution binding changed".into());
        }
        Ok(())
    };
    super::guarded(gate, epoch, bind, || Ok(()))
        .await
        .map_err(problem)?
}

#[cfg(unix)]
pub(super) async fn launch_bound(
    pool: &PgPool,
    channel: u64,
    relay: &Arc<RelayLaunch>,
    host: Arc<dyn HerdrLaunchHost>,
    gate: &OwnershipGate,
    epoch: u64,
) -> Result<(), String> {
    let plan = relay.plan();
    let owner = &plan.owner;
    let create = herdr_launch::launch_herdr_session_as(
        pool,
        HerdrLaunch {
            child: None,
            endpoint: Some(plan.endpoint.clone()),
            owner: owner.clone(),
            channel_id: Some(channel),
            expected_native_session_id: None,
            resume: false,
            resume_start: None,
            provider_root: None,
        },
        (plan.identity, Some(relay.clone())),
        |_| {
            Ok(HerdrLaunchCommand {
                cwd: relay.cwd().to_owned(),
                command: relay.command().to_owned(),
            })
        },
        host,
    );
    let bind = async {
        let HerdrLaunchOutcome::Launched {
            execution_nonce,
            location,
            evidence: Ok(()),
        } = create.await.map_err(problem)?
        else {
            return Err("agy launch is not bound to its approved execution".to_owned());
        };
        let HostedLookup::Found(row) =
            load_hosted_execution_pg(pool, lookup(owner, plan.identity)).await
        else {
            return Err("agy recorded execution binding disappeared".into());
        };
        if execution_nonce != plan.nonce()
            || !matches!(&row.record, HostedRecord::Known(record)
                if record.location.as_ref() == Some(&location)
                    && record.source_ref.initial_source == relay.cancel_source())
            || bind_pg(pool, &row, owner, &execution_nonce)
                .await
                .map_err(problem)?
                != HostedCasOutcome::Written
        {
            return Err("agy recorded execution binding changed".into());
        }
        Ok(())
    };
    super::guarded(gate, epoch, bind, || Ok(()))
        .await
        .map_err(problem)?
}

async fn launch_and_prompt(
    turn: ApprovedTurn<'_>,
    port: &impl LiveTransport,
    delivery: &impl DeliveryLease,
    live: &mut LiveReplay<'_>,
) -> Result<Plan, ProduceFailure> {
    if crate::services::provider::cancel_requested(turn.cancel.as_deref()) {
        return Err("agy recorded turn cancelled before launch".into());
    }
    let plan = turn.placement.launch.plan();
    let owner = &plan.owner;
    if !turn.placement.reattach {
        launch_bound(
            turn.pool,
            turn.lease.key.destination.get(),
            &turn.placement.launch,
            turn.placement.host,
            turn.gate,
            turn.epoch.get(),
        )
        .await
        .map_err(|error| {
            tracing::warn!(channel = turn.lease.key.destination.get(), %error, "agy binding failed");
            "setup_incomplete"
        })?;
    }
    let HostedLookup::Found(row) =
        load_hosted_execution_pg(turn.pool, lookup(owner, plan.identity)).await
    else {
        return Err("agy recorded execution binding disappeared".into());
    };
    let raw = row
        .provider_session_ids(turn.pool)
        .await?
        .ok_or("agy selector row changed")?
        .raw_provider_session_id;
    let HostedRecord::Known(record) = row.record else {
        return Err("agy recorded execution binding unreadable".into());
    };
    if record.state != HostedState::Bound
        || record.owner != *owner
        || record.execution_nonce != plan.nonce()
    {
        return Err("agy recorded execution binding changed".into());
    }
    let mut observer = Writer {
        translations: Translations::default(),
        heartbeat_interval: turn.heartbeat_interval,
        root: turn.root,
        handoff: turn.handoff,
        live,
        port,
        delivery,
        pool: turn.pool,
        record: *record,
        raw,
        turn_nonce: turn.lease.key.nonce,
        cancel: turn.cancel.clone(),
        started: Utc::now(),
        plan: None,
        channel: turn.lease.key.destination.get(),
        overlay: &turn.request.auth_overlay,
    };
    let request = turn.request;
    let recorded = RecordedRequest {
        key: turn.lease.key,
        prompt: &request.prompt,
        system: request.system_prompt.as_deref(),
        model: request.model.as_deref(),
        effort: request.effort.as_deref(),
        resume: turn.placement.selector.as_deref(),
        cancel: turn.cancel.as_deref(),
        budget: request.timeout,
    };
    prompt_recorded(
        &turn.placement.launch,
        recorded,
        (turn.gate, turn.epoch.get()),
        &mut observer,
    )
    .await?;
    observer
        .plan
        .ok_or_else(|| ProduceFailure::Held("agy output awaits a terminal seal".into()))
}

fn problem(error: impl std::fmt::Debug) -> String {
    format!("agy recorded custody held: {error:?}")
}

struct Writer<'a, 'b, P, L> {
    translations: Translations,
    heartbeat_interval: std::time::Duration,
    root: &'a Path,
    handoff: Option<PromptHandedOff<'a>>,
    live: &'a mut LiveReplay<'b>,
    port: &'a P,
    delivery: &'a L,
    pool: &'a PgPool,
    record: HostedExecution,
    raw: Option<String>,
    turn_nonce: Uuid,
    cancel: Option<Arc<crate::services::provider::CancelToken>>,
    started: DateTime<Utc>,
    plan: Option<Plan>,
    channel: u64,
    overlay: &'a ProviderAuthOverlay,
}

pub async fn footer_quota(
    pool: &PgPool,
    channel: u64,
    overlay: &ProviderAuthOverlay,
    model: Option<&str>,
    now: DateTime<Utc>,
) -> Option<Quota> {
    if !overlay.is_default() || !usage_footer::enabled(Some(pool), channel).await {
        return None;
    }
    crate::services::turn_summary_line::quota::antigravity::for_prompt(
        Some(DEFAULT_PROFILE_ID),
        model,
        now,
    )
}

impl<P: LiveTransport, L: DeliveryLease> RecordedObserver for Writer<'_, '_, P, L> {
    fn may_recover(&self) -> bool {
        self.plan.is_none() && self.live.may_recover()
    }

    fn on_handed_off(&mut self) {
        if let Some(handed_off) = self.handoff.take() {
            handed_off();
        }
    }

    fn steering_enabled(&self) -> bool {
        true
    }

    fn steering_cancel(&self) -> Option<Arc<crate::services::provider::CancelToken>> {
        self.cancel.clone()
    }

    async fn discard(&mut self, selector: &str) -> Result<(), String> {
        let owner = &self.record.owner;
        let cleared = sqlx::query(
            "UPDATE sessions SET raw_provider_session_id=NULL
               WHERE provider='antigravity' AND identity_kind='discord_channel'
                 AND discord_token_hash=$1 AND channel_id=$2 AND instance_id=$3
                 AND hosted_execution=$4 AND raw_provider_session_id=$5
                 AND (active_turn_nonce IS NULL OR active_turn_nonce=$6 OR status IN ('idle','disconnected'))",
        )
        .bind(&owner.discord_token_hash).bind(&owner.channel_id).bind(&owner.owner_node)
        .bind(sqlx::types::Json(&self.record)).bind(selector).bind(self.turn_nonce.to_string())
        .execute(self.pool).await.map_err(problem)?;
        if cleared.rows_affected() != 1 {
            return Err("agy rejected selector no longer belongs to the launch".into());
        }
        self.raw = None;
        Ok(())
    }

    async fn bind(&mut self, session: &str) -> Result<(), String> {
        let owner = &self.record.owner;
        let saved = sqlx::query(
            "UPDATE sessions SET raw_provider_session_id=$1, status='turn_active',
                    active_turn_nonce=$7, last_heartbeat=NOW()
               WHERE provider='antigravity' AND identity_kind='discord_channel'
                 AND discord_token_hash=$2 AND channel_id=$3 AND instance_id=$4
                 AND hosted_execution=$5 AND (raw_provider_session_id IS NOT DISTINCT FROM $6 OR raw_provider_session_id=$1)
                 AND (active_turn_nonce IS NULL OR active_turn_nonce=$7 OR status IN ('idle','disconnected'))",
        )
        .bind(session).bind(&owner.discord_token_hash).bind(&owner.channel_id).bind(&owner.owner_node)
        .bind(sqlx::types::Json(&self.record)).bind(&self.raw).bind(self.turn_nonce.to_string()).execute(self.pool).await.map_err(problem)?;
        if saved.rows_affected() != 1 {
            return Err("agy recorded selector no longer belongs to the launch".into());
        }
        self.raw = Some(session.to_owned());
        Ok(())
    }

    fn heartbeat_interval(&self) -> std::time::Duration {
        self.heartbeat_interval
    }

    async fn heartbeat(&mut self) -> Result<(), String> {
        let owner = &self.record.owner;
        match sqlx::query(
            "UPDATE sessions SET last_heartbeat=NOW()
               WHERE provider='antigravity' AND identity_kind='discord_channel'
                 AND discord_token_hash=$1 AND channel_id=$2 AND instance_id=$3
                 AND hosted_execution=$4 AND raw_provider_session_id=$5
                 AND active_turn_nonce=$6 AND status='turn_active'",
        )
        .bind(&owner.discord_token_hash)
        .bind(&owner.channel_id)
        .bind(&owner.owner_node)
        .bind(sqlx::types::Json(&self.record))
        .bind(&self.raw)
        .bind(self.turn_nonce.to_string())
        .execute(self.pool)
        .await
        {
            Ok(result) if result.rows_affected() != 1 => {
                Err("agy recorded heartbeat ownership changed".into())
            }
            Err(error) => {
                tracing::warn!(channel = self.channel, %error, "agy recorded heartbeat unavailable");
                Ok(())
            }
            Ok(_) => Ok(()),
        }
    }

    async fn background_ready(&mut self) {
        self.translations.ready().await;
    }

    async fn flush_background(&mut self) -> Result<(), String> {
        if self.plan.is_none()
            && self
                .live
                .apply_translations(&mut self.translations)
                .map_err(problem)?
        {
            match self.live.drain_all(self.port, self.delivery).await {
                Err(super::Error::Authority) => return Err(problem(super::Error::Authority)),
                Ok(super::Progress::Complete) => {}
                result => tracing::warn!(?result, "agy thinking edit remains in custody"),
            }
        }
        Ok(())
    }

    async fn observed(&mut self, prompt: &RecordedPrompt) -> Result<(), String> {
        if self.plan.is_some() {
            return Ok(());
        }
        let thoughts = self
            .live
            .capture(self.root, &prompt.output, prompt.terminal.as_ref())
            .map_err(problem)?;
        self.translations.start(thoughts);
        if prompt.terminal.is_none() {
            self.live
                .apply_translations(&mut self.translations)
                .map_err(problem)?;
        }
        let drained = self.live.drain_all(self.port, self.delivery).await;
        if let Err(error) = &drained {
            tracing::warn!(?error, "agy activity remains in custody");
        }
        if prompt.terminal.is_some() {
            let (key, execution) = prompt.ownership();
            let members = crate::services::agy_acp::steering::members(self.pool, key, execution)
                .await
                .map_err(problem)?;
            let ended = prompt.terminal_at.unwrap_or_else(Utc::now);
            let quota = footer_quota(
                self.pool,
                self.channel,
                self.overlay,
                prompt.output.model.as_ref().map(|model| model.id.as_str()),
                Utc::now(),
            )
            .await;
            let plan = self
                .live
                .seal(prompt, Some((self.started, ended)), &members, quota)
                .map_err(problem)?;
            std::mem::take(&mut self.translations)
                .park((key, execution), plan.done_body().is_some());
            if !matches!(drained, Ok(super::Progress::Complete)) {
                return Err(problem(drained));
            }
            self.plan = Some(plan);
        }
        Ok(())
    }
}
