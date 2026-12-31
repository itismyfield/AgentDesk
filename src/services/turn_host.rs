use sqlx::PgPool;

use crate::config::session_hosts::{self, ChannelEndpoint};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLookup, HostedLookupKey, HostedObservation, HostedOwner, HostedRecord,
    HostedState, load_hosted_execution_pg,
};
use crate::domain::provider::ProviderKind;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::agy_acp::plan::RecordedStdio;
use crate::services::codex::fresh_start::writer_refusal;
use crate::services::codex_tui::canary::CANARY_TMUX;
use crate::services::hosted_admission::{self, StopCause};
use crate::services::hosted_launch::{HostedLaunchEndpoint, o_bootstrap_base, o_writer_ready};
use crate::services::session_host::host_decision::HoldReason;
use crate::services::session_host::registry;
use crate::services::session_host::surface_policy::{self, mode};
use crate::services::session_host::terminal_choice::Mode;
use crate::services::session_host::thread_host::{self, RecordedSeat};
pub use crate::services::session_host::thread_launch::HostedTurnPlan;
use crate::services::session_host::thread_launch::{
    HostedLaunchKind, ThreadLaunch, ThreadLaunchFacts, live_elsewhere,
};

#[derive(Debug)]
pub enum TurnHost {
    NonTerminal,
    Hosted(Box<HostedTurnPlan>),
    Refused(HostedRefusal),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionMode {
    Interactive,
    NonTerminal,
}

impl ExecutionMode {
    pub fn for_request(provider: &ProviderKind, channel: u64, logical: Option<&str>) -> Self {
        if logical.is_some()
            || !matches!(
                thread_host::parent_policy_for(channel, provider.as_str()),
                thread_host::PolicyHost::Unconfigured
            )
        {
            Self::for_channel(provider, channel)
        } else {
            Self::NonTerminal
        }
    }

    pub fn for_channel(provider: &ProviderKind, channel: u64) -> Self {
        use crate::services::provider_hosting::resolve_provider_session_selection_with_channel;
        if resolve_provider_session_selection_with_channel(provider, true, Some(channel))
            .requested_tui_hosting
        {
            Self::Interactive
        } else {
            Self::NonTerminal
        }
    }
}

impl HostedTurnPlan {
    pub fn switched_on(&self, provider: &ProviderKind) -> bool {
        registry::takes_turns(self.host, provider)
    }

    pub fn places(&self, record: &HostedExecution) -> bool {
        let endpoint = &self.endpoint;
        record.location.as_ref().is_some_and(|at| {
            at.host == self.host.as_str()
                && at.execution_node == endpoint.execution_node
                && at.endpoint_config_key == endpoint.config_key
                && at.socket_addr == endpoint.socket_addr
                && at.named_session == endpoint.session_name
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostedRefusal {
    HostUnconfigured,
    HostedUnconfigured { state: Option<HostedState> },
    ProviderUnsupported { provider: String },
    EndpointNotLocal { node: String },
    HostedRowUnreadable { detail: String },
    AdmissionStopped { cause: StopCause },
    OWriterNotReady,
    ExecutorNotWired,
    RecordedPlanHeld { detail: &'static str },
}

impl HostedRefusal {
    pub fn reason_code(&self) -> &'static str {
        match self {
            Self::HostUnconfigured => "host_unconfigured",
            Self::HostedUnconfigured { .. } => "hosted_session_unconfigured",
            Self::ProviderUnsupported { .. } => "provider_unsupported",
            Self::EndpointNotLocal { .. } => "endpoint_not_local",
            Self::HostedRowUnreadable { .. } => "hosted_row_unreadable",
            Self::AdmissionStopped { .. } => "admission_stopped",
            Self::OWriterNotReady => "o_writer_not_ready",
            Self::ExecutorNotWired => "executor_not_wired",
            Self::RecordedPlanHeld { .. } => "recorded_plan_held",
        }
    }
}

impl std::fmt::Display for HostedRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("session turn refused: ")?;
        f.write_str(self.reason_code())?;
        match self {
            Self::HostedUnconfigured { state } => write!(f, "(state={state:?})"),
            Self::ProviderUnsupported { provider } => write!(f, "({provider})"),
            Self::EndpointNotLocal { node } => write!(f, "({node})"),
            Self::HostedRowUnreadable { detail } => write!(f, "({detail})"),
            Self::AdmissionStopped { cause } => write!(f, "({})", cause.as_str()),
            Self::HostUnconfigured | Self::OWriterNotReady | Self::ExecutorNotWired => Ok(()),
            Self::RecordedPlanHeld { detail } => write!(f, "({detail})"),
        }
    }
}

pub(crate) type RowRead = Result<Option<HostedObservation>, String>;

fn hosted_trace(row: &RowRead) -> Option<Option<HostedState>> {
    let Ok(Some(observed)) = row else {
        return None;
    };
    match &observed.record {
        HostedRecord::Legacy => None,
        HostedRecord::Known(record) if record.state == HostedState::Retired => None,
        HostedRecord::Known(record) => Some(Some(record.state)),
        HostedRecord::Unknown(_) => Some(None),
    }
}

pub async fn read_row(pool: Option<&PgPool>, session_key: Option<&str>) -> RowRead {
    let pool = pool.filter(|pool| !pool.is_closed()).ok_or("no database")?;
    let Some(session_key) = session_key else {
        return Ok(None);
    };
    match load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(session_key)).await {
        HostedLookup::Found(observed) => Ok(Some(observed)),
        HostedLookup::Missing => Ok(None),
        HostedLookup::Unknown(detail) => Err(detail),
        HostedLookup::Conflict(kind) => Err(format!("{kind:?}")),
    }
}

fn check_placement(row: &RowRead, endpoint: &ChannelEndpoint) -> Result<(), HostedRefusal> {
    if let Ok(Some(observed)) = row
        && let HostedRecord::Known(record) = &observed.record
        && live_elsewhere(record, endpoint)
    {
        return Err(HostedRefusal::HostedUnconfigured {
            state: Some(record.state),
        });
    }
    Ok(())
}

fn planned_row(read: RowRead) -> Result<Option<HostedObservation>, HostedRefusal> {
    if hosted_trace(&read) == Some(None) {
        return Err(HostedRefusal::HostedRowUnreadable {
            detail: "hosted execution record is unreadable".into(),
        });
    }
    read.map_err(|detail| HostedRefusal::HostedRowUnreadable { detail })
}

pub async fn for_turn(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: Option<&str>,
) -> TurnHost {
    for_key(
        pool,
        provider,
        channel_id,
        session_key,
        ExecutionMode::Interactive,
    )
    .await
}

pub async fn for_key(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: Option<&str>,
    mode: ExecutionMode,
) -> TurnHost {
    if surface_policy::project_status(channel_id).is_none() {
        return TurnHost::Refused(HostedRefusal::OWriterNotReady);
    }
    let unsupported = || {
        TurnHost::Refused(HostedRefusal::ProviderUnsupported {
            provider: provider.as_str().into(),
        })
    };
    if thread_host::allows_direct(channel_id) && surface_policy::uses_relay(provider, channel_id) {
        return match thread_host::parent_policy(channel_id) {
            thread_host::PolicyHost::Unknown(reason) => {
                TurnHost::Refused(HostedRefusal::HostedRowUnreadable {
                    detail: reason.into(),
                })
            }
            _ => unsupported(),
        };
    }
    let (host, verified_bound) = resolve(pool, provider, channel_id, session_key, mode, true).await;
    if *provider == ProviderKind::Antigravity {
        if matches!(host, TurnHost::NonTerminal) {
            return unsupported();
        }
    } else {
        thread_host::record_judged(
            channel_id,
            provider,
            recorded_execution(&host, verified_bound),
        );
    }
    host
}

fn recorded_execution(host: &TurnHost, verified_bound: bool) -> Option<bool> {
    match host {
        TurnHost::Hosted(_) => verified_bound.then_some(true),
        TurnHost::NonTerminal => None,
        TurnHost::Refused(
            HostedRefusal::ProviderUnsupported { .. }
            | HostedRefusal::EndpointNotLocal { .. }
            | HostedRefusal::AdmissionStopped { .. }
            | HostedRefusal::OWriterNotReady
            | HostedRefusal::ExecutorNotWired,
        ) => verified_bound.then_some(true),
        TurnHost::Refused(
            HostedRefusal::HostUnconfigured
            | HostedRefusal::HostedUnconfigured { .. }
            | HostedRefusal::HostedRowUnreadable { .. }
            | HostedRefusal::RecordedPlanHeld { .. },
        ) => None,
    }
}

pub use thread_host::recorded_seat;

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn recorded_endpoint_for_test(channel: u64, logical: u64) -> Option<HostedLaunchEndpoint> {
    match recorded_seat(channel, logical, "antigravity")? {
        RecordedSeat::Core(core) => Some(launch_endpoint(core)),
        RecordedSeat::Direct => None,
    }
}

pub async fn for_planned_turn(
    pool: Option<&PgPool>,
    plan: &crate::services::agy_acp::plan::ExecutionPlan,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: Option<&str>,
) -> TurnHost {
    let host = match &plan.recorded {
        None => return for_turn(pool, provider, channel_id, session_key).await,
        Some(recorded) => {
            match recorded_plan(pool, recorded, provider, channel_id, session_key).await {
                Ok(Some(plan)) => configured_turn(Ok(plan)),
                Ok(None) => TurnHost::NonTerminal,
                Err(refusal) => TurnHost::Refused(refusal),
            }
        }
    };
    thread_host::record_judged(channel_id, provider, None);
    host
}

pub async fn for_observation(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: Option<&str>,
) -> TurnHost {
    for_observation_in_mode(
        pool,
        provider,
        channel_id,
        session_key,
        ExecutionMode::Interactive,
    )
    .await
}

pub async fn for_observation_in_mode(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: Option<&str>,
    mode: ExecutionMode,
) -> TurnHost {
    resolve(pool, provider, channel_id, session_key, mode, false)
        .await
        .0
}

pub async fn session_start_is_cold(
    pool: &PgPool,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: Option<&str>,
    mode: ExecutionMode,
) -> bool {
    match for_observation_in_mode(Some(pool), provider, channel_id, session_key, mode).await {
        TurnHost::NonTerminal => true,
        #[cfg(unix)]
        TurnHost::Hosted(plan) => {
            let owner = expected_owner(provider, channel_id, session_key);
            session_name_start_is_cold(&plan, owner.as_ref()).await
        }
        #[cfg(not(unix))]
        TurnHost::Hosted(_) => false,
        TurnHost::Refused(_) => false,
    }
}

#[cfg(unix)]
async fn session_name_start_is_cold(plan: &HostedTurnPlan, owner: Option<&HostedOwner>) -> bool {
    use crate::services::session_host::{HostRecovery, recover};

    let record = match plan.row.as_ref().map(|row| &row.record) {
        None | Some(HostedRecord::Legacy) => return true,
        Some(HostedRecord::Known(record)) if Some(&record.owner) == owner => record,
        _ => return false,
    };
    match record.state {
        HostedState::Retired => return true,
        HostedState::Pending => return false,
        HostedState::Bound => {}
    }
    if !plan.places(record) {
        return false;
    }
    let Some(reader) = registry::reader_of(record) else {
        return false;
    };
    let record = record.clone();
    tokio::task::spawn_blocking(move || recover(&record, &*reader))
        .await
        .is_ok_and(|recovery| recovery == HostRecovery::Gone)
}

async fn resolve(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: Option<&str>,
    mode: ExecutionMode,
    execution: bool,
) -> (TurnHost, bool) {
    if mode == ExecutionMode::NonTerminal && provider != &ProviderKind::Antigravity {
        let row = if session_key.is_some() {
            read_row(pool, session_key).await
        } else {
            Ok(None)
        };
        return (unconfigured_turn(provider, mode, row), false);
    }
    let facts = ThreadLaunchFacts::new(channel_id, Some(provider));
    let preflight = facts.preflight(Some(provider));
    let child = preflight.is_none();
    let row = match (&preflight, session_key) {
        (Some(ThreadLaunch::Hosted { .. }), None) => Err("no planned session key".into()),
        (Some(ThreadLaunch::Unconfigured), None) => Ok(None),
        _ => read_row(pool, session_key).await,
    };
    let launch = preflight.unwrap_or_else(|| {
        let facts = match session_key {
            Some(_) => facts.with_observation(provider, session_key, &row),
            None => facts.with_unresolved_key(&row),
        };
        facts.judge(provider)
    });
    match launch {
        ThreadLaunch::Hosted { endpoint, kind } => {
            if let Err(refusal) = check_placement(&row, &endpoint) {
                return (TurnHost::Refused(refusal), false);
            }
            if *provider == ProviderKind::Antigravity
                && (!execution
                    || !crate::services::agy_acp::ENABLED
                        .load(std::sync::atomic::Ordering::Relaxed))
            {
                if child {
                    return (
                        TurnHost::Refused(HostedRefusal::RecordedPlanHeld {
                            detail: "thread ACP",
                        }),
                        false,
                    );
                }
                return (TurnHost::NonTerminal, false);
            }
            let verified_bound = child && kind == HostedLaunchKind::Bound;
            let plan = configured_plan(
                provider,
                channel_id,
                session_key,
                (endpoint, execution),
                row,
            );
            (configured_turn(plan), verified_bound)
        }
        ThreadLaunch::Hold(reason) => {
            let refusal = match hosted_trace(&row) {
                Some(state) => HostedRefusal::HostedUnconfigured { state },
                None => {
                    let detail = match reason {
                        HoldReason::Execution(detail) => detail,
                        reason => reason.to_string(),
                    };
                    HostedRefusal::HostedRowUnreadable { detail }
                }
            };
            (TurnHost::Refused(refusal), false)
        }
        ThreadLaunch::Unconfigured => (unconfigured_turn(provider, mode, row), false),
    }
}

fn unconfigured_turn(provider: &ProviderKind, mode: ExecutionMode, row: RowRead) -> TurnHost {
    if let Some(state) = hosted_trace(&row) {
        return TurnHost::Refused(HostedRefusal::HostedUnconfigured { state });
    }
    if mode == ExecutionMode::NonTerminal || *provider == ProviderKind::Antigravity {
        return match row {
            Err(detail) => TurnHost::Refused(HostedRefusal::HostedRowUnreadable { detail }),
            Ok(_) => TurnHost::NonTerminal,
        };
    }
    TurnHost::Refused(HostedRefusal::HostUnconfigured)
}

pub(crate) fn is_live_thread_endpoint(
    channel: u64,
    provider: &ProviderKind,
    key: Option<&str>,
    row: &RowRead,
    endpoint: &ChannelEndpoint,
) -> bool {
    let Some(HostedRecord::Known(record)) = row
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .map(|row| &row.record)
    else {
        return false;
    };
    record.state == HostedState::Bound
        && expected_owner(provider, channel, key).as_ref() == Some(&record.owner)
        && record
            .location
            .as_ref()
            .is_some_and(|at| at.is_at(endpoint.location_fields(), &endpoint.session_name))
}

pub async fn refusal_before_turn<F>(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: impl FnOnce() -> F,
    mode: ExecutionMode,
) -> Option<HostedRefusal>
where
    F: std::future::Future<Output = Option<String>>,
{
    let key = session_key().await;
    match for_key(pool, provider, channel_id, key.as_deref(), mode).await {
        TurnHost::NonTerminal => Some(HostedRefusal::HostUnconfigured),
        TurnHost::Refused(refusal) => Some(refusal),
        TurnHost::Hosted(plan) => {
            (!plan.switched_on(provider)).then_some(HostedRefusal::ExecutorNotWired)
        }
    }
}

pub async fn intake_refusal_before_turn<F>(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: impl FnOnce() -> F,
) -> Option<HostedRefusal>
where
    F: std::future::Future<Output = Option<String>>,
{
    intake_refusal_before_turn_in_mode(
        pool,
        provider,
        channel_id,
        session_key,
        ExecutionMode::for_channel(provider, channel_id),
    )
    .await
}

pub use refusal_before_turn as intake_refusal_before_turn_in_mode;

fn configured_turn(plan: Result<HostedTurnPlan, HostedRefusal>) -> TurnHost {
    match plan {
        Ok(plan) => TurnHost::Hosted(Box::new(plan)),
        Err(refusal) => TurnHost::Refused(refusal),
    }
}

fn configured_plan(
    provider: &ProviderKind,
    channel_id: u64,
    session_key: Option<&str>,
    (endpoint, execution): (ChannelEndpoint, bool),
    observed: RowRead,
) -> Result<HostedTurnPlan, HostedRefusal> {
    let kind = match provider {
        ProviderKind::Claude => RuntimeHandoffKind::ClaudeTui,
        ProviderKind::Codex if !execution || registry::takes_turns(endpoint.host, provider) => {
            RuntimeHandoffKind::CodexTui
        }
        _ => {
            let provider = provider.as_str().to_owned();
            return Err(HostedRefusal::ProviderUnsupported { provider });
        }
    };
    if session_hosts::local_node().as_deref() != Some(endpoint.execution_node.as_str()) {
        let node = endpoint.execution_node;
        return Err(HostedRefusal::EndpointNotLocal { node });
    }
    if execution {
        let now = mode(provider, channel_id);
        let provider = provider.as_str().to_owned();
        match now {
            Ok(Mode::Tui) => {}
            Ok(Mode::Stream) => return Err(HostedRefusal::ProviderUnsupported { provider }),
            Err(_) => return Err(HostedRefusal::OWriterNotReady),
        }
    }
    let row = planned_row(observed)?;
    let bootstrap = if execution {
        hosted_admission::check().map_err(|cause| HostedRefusal::AdmissionStopped { cause })?;
        let ready = o_writer_ready(channel_id, kind);
        #[cfg(unix)]
        let ready = ready
            || (kind == RuntimeHandoffKind::ClaudeTui
                && (claude_missing_eligible(channel_id, session_key, row.as_ref(), &endpoint)
                    || first_child_launch(channel_id, provider, row.as_ref())));
        if ready {
            false
        } else if kind == RuntimeHandoffKind::CodexTui
            && bootstrap_eligible(provider, channel_id, session_key, row.as_ref())
        {
            true
        } else {
            return Err(HostedRefusal::OWriterNotReady);
        }
    } else {
        false
    };
    Ok(HostedTurnPlan {
        host: endpoint.host,
        endpoint: launch_endpoint(endpoint),
        row,
        bootstrap,
    })
}

async fn recorded_plan(
    pool: Option<&PgPool>,
    plan: &RecordedStdio,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: Option<&str>,
) -> Result<Option<HostedTurnPlan>, HostedRefusal> {
    let held = |detail| Err(HostedRefusal::RecordedPlanHeld { detail });
    let seat = recorded_seat(channel_id, plan.logical_channel, provider.as_str())
        .filter(|_| surface_policy::uses_relay(provider, channel_id));
    let at = match seat {
        Some(RecordedSeat::Core(core)) => Some(core),
        Some(RecordedSeat::Direct) => None,
        None => return held("endpoint"),
    };
    let endpoint = at.clone().map(launch_endpoint);
    if endpoint.as_ref() != plan.endpoint() {
        return held("endpoint");
    }
    if plan.owner.channel_id != channel_id.to_string() || plan.owner.provider != provider.as_str() {
        return held("owner");
    }
    let row = match session_key {
        Some(_) => read_row(pool, session_key).await,
        None => Err("no planned session key".into()),
    };
    if let Some(at) = &at {
        check_placement(&row, at)?;
    }
    let row = planned_row(row)?;
    if let Some(HostedRecord::Known(record)) = row.as_ref().map(|row| &row.record)
        && record.owner != plan.owner
    {
        return held("owner");
    }
    hosted_admission::check().map_err(|cause| HostedRefusal::AdmissionStopped { cause })?;
    Ok(at.zip(endpoint).map(|(at, endpoint)| HostedTurnPlan {
        host: at.host,
        endpoint,
        row,
        bootstrap: false,
    }))
}

#[cfg(unix)]
fn first_child_launch(
    channel: u64,
    provider: &ProviderKind,
    row: Option<&HostedObservation>,
) -> bool {
    use crate::services::claude::hosted_turn::unsent_child;
    use crate::services::hosted_launch::ChildLaunchPermit;
    let thread_host::PolicyHost::Hosted {
        via_parent: Some(parent),
        ..
    } = thread_host::parent_policy_for(channel, provider.as_str())
    else {
        return false;
    };
    let unsent = |record: &HostedExecution| match record.state {
        HostedState::Pending => record.launch.is_some(),
        _ => unsent_child(record, parent).is_ok(),
    };
    let row = row
        .filter(|row| !matches!(&row.record, HostedRecord::Known(record) if unsent(record)))
        .cloned();
    ChildLaunchPermit::eligible(
        channel,
        parent,
        true,
        &Ok(row),
        crate::services::tui_o::cutover::claude_thread::launch_policy,
        o_writer_ready,
    )
}

#[cfg(unix)]
pub fn claude_missing_eligible(
    channel: u64,
    session_key: Option<&str>,
    row: Option<&HostedObservation>,
    _: &ChannelEndpoint,
) -> bool {
    use crate::services::claude::hosted_turn::handoff;
    let Some(HostedRecord::Known(record)) = row.map(|observed| &observed.record) else {
        return false;
    };
    let admits: fn(u64, &str, &str) -> bool = match &record.location {
        Some(_) => handoff::missing_writer_admits,
        None if record.expected.is_none() => handoff::missing_writer_admits_unplaced,
        _ => return false,
    };
    record.state == HostedState::Retired
        && expected_owner(&ProviderKind::Claude, channel, session_key).as_ref()
            == Some(&record.owner)
        && hold_released(&record.execution_nonce)
        && o_bootstrap_base(channel, RuntimeHandoffKind::ClaudeTui)
        && admits(channel, &record.owner.logical_key, &record.execution_nonce)
}

fn bootstrap_eligible(
    provider: &ProviderKind,
    channel: u64,
    session_key: Option<&str>,
    row: Option<&HostedObservation>,
) -> bool {
    use crate::services::tui_prompt_dedupe::{hosted_bootstrap_vacant, hosted_listing};

    if hosted_bootstrap_vacant(channel).is_err() {
        return false;
    }
    let Some(HostedRecord::Known(record)) = row.map(|observed| &observed.record) else {
        return false;
    };
    record.state == HostedState::Retired
        && record.owner.logical_key == CANARY_TMUX
        && expected_owner(provider, channel, session_key).as_ref() == Some(&record.owner)
        && hosted_listing(CANARY_TMUX)
            .is_none_or(|(listed, active)| !active && listed == record.execution_nonce)
        && hold_released(&record.execution_nonce)
        && o_bootstrap_base(channel, RuntimeHandoffKind::CodexTui)
        && writer_refusal(channel).is_none()
}

pub fn expected_owner(
    provider: &ProviderKind,
    channel: u64,
    session_key: Option<&str>,
) -> Option<HostedOwner> {
    let identity = crate::domain::session_identity::SessionIdentity::parse(session_key?)?;
    let (owner_node, root) = runtime_owner_scope()?;
    Some(HostedOwner {
        provider: provider.as_str().into(),
        discord_token_hash: identity.token_hash?,
        channel_id: channel.to_string(),
        logical_key: identity.tmux_name,
        owner_node,
        runtime_root: root.display().to_string(),
    })
}

fn runtime_owner_scope() -> Option<(String, std::path::PathBuf)> {
    Some((session_hosts::local_node()?, crate::config::runtime_root()?))
}

pub(crate) fn owns_recorded_runtime(owner: &HostedOwner) -> bool {
    runtime_owner_scope().is_some_and(|(node, root)| {
        owner.owner_node == node && std::path::Path::new(&owner.runtime_root) == root
    })
}

#[cfg(unix)]
fn hold_released(nonce: &str) -> bool {
    crate::services::claude::hosted_turn::input_held(nonce) == Ok(false)
}

#[cfg(not(unix))]
fn hold_released(_nonce: &str) -> bool {
    false
}

pub fn bootstrap_watched(provider: &ProviderKind, channel: u64) -> bool {
    *provider == ProviderKind::Codex
        && crate::services::hosted_launch::hosted_canary(channel)
        && cfg!(unix)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeldLook {
    Ready,
    Wait,
    Unread,
}

pub async fn held_look(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel: u64,
    session_key: Option<&str>,
) -> HeldLook {
    if !bootstrap_watched(provider, channel) {
        return HeldLook::Ready;
    }
    if !o_writer_ready(channel, RuntimeHandoffKind::CodexTui)
        && (crate::services::tui_prompt_dedupe::hosted_bootstrap_vacant(channel).is_err()
            || writer_refusal(channel).is_some())
    {
        return HeldLook::Wait;
    }
    match for_turn(pool, provider, channel, session_key).await {
        TurnHost::Refused(HostedRefusal::OWriterNotReady) => HeldLook::Wait,
        TurnHost::Refused(
            HostedRefusal::HostedRowUnreadable { .. } | HostedRefusal::AdmissionStopped { .. },
        ) => HeldLook::Unread,
        _ => HeldLook::Ready,
    }
}

pub(crate) fn seed_child(
    context: &crate::services::tui_prompt_dedupe::binding_context::BindingContext,
    channel: u64,
    endpoint: &HostedLaunchEndpoint,
) {
    if context.channel_id == Some(channel)
        && let Some(provider) = ProviderKind::from_str(&context.provider)
        && let Some(parent) = context.thread_parent()
        && matches!(thread_host::parent_policy_for(channel,provider.as_str()),thread_host::PolicyHost::Hosted{via_parent:Some(id),..} if id==parent)
        && let Some(route) = thread_host::reattach_route_for(channel, provider.as_str())
        && launch_endpoint(route.endpoint.clone()) == *endpoint
    {
        thread_host::record_reconnected(channel, &provider, route);
    }
}

pub fn launch_endpoint(endpoint: ChannelEndpoint) -> HostedLaunchEndpoint {
    HostedLaunchEndpoint {
        execution_node: endpoint.execution_node,
        config_key: endpoint.key,
        socket_addr: endpoint.socket_path.display().to_string(),
        session_name: endpoint.session_name,
    }
}

#[cfg(test)]
#[path = "turn_host_tests.rs"]
pub(crate) mod tests;

pub fn permits_cold_dispatch(host: &TurnHost) -> bool {
    match host {
        TurnHost::Hosted(plan) => plan.row.as_ref().is_none_or(|row| match &row.record {
            HostedRecord::Legacy => true,
            HostedRecord::Known(record) => record.state == HostedState::Retired,
            HostedRecord::Unknown(_) => false,
        }),
        TurnHost::NonTerminal => true,
        TurnHost::Refused(_) => false,
    }
}

pub async fn recheck_cold_dispatch(
    host: &TurnHost,
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel: u64,
    key: Option<&str>,
) -> bool {
    if !permits_cold_dispatch(host) {
        return false;
    }
    let row = if key.is_some() {
        match read_row(pool, key).await {
            Ok(row) => row,
            Err(_) => return false,
        }
    } else {
        None
    };
    match host {
        TurnHost::Hosted(plan) => match (plan.row.as_ref(), row.as_ref()) {
            (None, None) => key.is_some(),
            (Some(selected), Some(current))
                if selected.session_id() == current.session_id()
                    && selected.record == current.record =>
            {
                match &current.record {
                    HostedRecord::Known(record) => {
                        expected_owner(provider, channel, key).as_ref() == Some(&record.owner)
                    }
                    HostedRecord::Legacy => true,
                    _ => false,
                }
            }
            _ => false,
        },
        TurnHost::NonTerminal => hosted_trace(&Ok(row)).is_none(),
        TurnHost::Refused(_) => false,
    }
}
