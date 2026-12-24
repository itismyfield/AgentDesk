use sqlx::PgPool;

use crate::config::session_hosts::{self, ChannelEndpoint};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLookup, HostedLookupKey, HostedObservation, HostedOwner, HostedRecord,
    HostedState, load_hosted_execution_pg,
};
use crate::domain::host_observation::HostKind;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::agy_acp::plan::RecordedStdio;
use crate::services::codex::fresh_start::writer_refusal;
use crate::services::codex_tui::canary::CANARY_TMUX;
use crate::services::herdr_admission::{self, StopCause};
use crate::services::herdr_launch::{HerdrLaunchEndpoint, o_bootstrap_base, o_writer_ready};
use crate::services::provider::ProviderKind;
use crate::services::session_host::host_decision::HoldReason;
use crate::services::session_host::thread_host;
use crate::services::session_host::thread_launch::{
    HerdrLaunchKind, ThreadLaunch, ThreadLaunchFacts,
};
use crate::services::tui_prompt_dedupe::herdr_bootstrap_pin;

#[derive(Debug)]
pub enum TurnHost {
    NonTerminal,
    StreamJson,
    Hosted(Box<HerdrTurnPlan>),
    Refused(HerdrRefusal),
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
                thread_host::parent_policy(channel),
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

#[derive(Debug)]
pub struct HerdrTurnPlan {
    pub host: HostKind,
    pub endpoint: HerdrLaunchEndpoint,
    /// `None` while the channel has no sessions row yet.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub row: Option<HostedObservation>,
    /// The retired canary's launch its blocked writer waits for; the launch reads the old pane's
    /// vacancy again before its Pending row.
    pub bootstrap: bool,
}

impl HerdrTurnPlan {
    /// Herdr turns have their own provider switches; a session core has none.
    pub fn switched_on(&self, provider: &ProviderKind) -> bool {
        self.host != HostKind::Herdr || herdr_turn_switched_on_for(provider)
    }

    /// Whether `record` is placed at this plan's host and endpoint.
    pub fn places(&self, record: &HostedExecution) -> bool {
        let endpoint = &self.endpoint;
        record.location.as_ref().is_some_and(|at| {
            at.host == self.host.as_str()
                && at.execution_node == endpoint.execution_node
                && at.endpoint_config_key == endpoint.config_key
                && at.socket_addr == endpoint.socket_addr
                && at.named_session == endpoint.herdr_session
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HerdrRefusal {
    HostUnconfigured,
    /// The row holds a Pending or Bound Herdr execution (`None`: an unreadable record) but the
    /// channel is not configured.
    HostedHerdrUnconfigured {
        state: Option<HostedState>,
    },
    ProviderUnsupported {
        provider: String,
    },
    EndpointNotLocal {
        node: String,
    },
    HostedRowUnreadable {
        detail: String,
    },
    AdmissionStopped {
        cause: StopCause,
    },
    OWriterNotReady,
    ExecutorNotWired,
    /// A recorded relay plan names another endpoint or owner than the channel and its row.
    RecordedPlanHeld {
        detail: &'static str,
    },
}

impl HerdrRefusal {
    pub fn reason_code(&self) -> &'static str {
        match self {
            Self::HostUnconfigured => "host_unconfigured",
            Self::HostedHerdrUnconfigured { .. } => "hosted_herdr_unconfigured",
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

impl std::fmt::Display for HerdrRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("herdr turn refused: ")?;
        f.write_str(self.reason_code())?;
        match self {
            Self::HostedHerdrUnconfigured { state } => write!(f, "(state={state:?})"),
            Self::ProviderUnsupported { provider } => write!(f, "({provider})"),
            Self::EndpointNotLocal { node } => write!(f, "({node})"),
            Self::HostedRowUnreadable { detail } => write!(f, "({detail})"),
            Self::AdmissionStopped { cause } => write!(f, "({})", cause.as_str()),
            Self::HostUnconfigured | Self::OWriterNotReady | Self::ExecutorNotWired => Ok(()),
            Self::RecordedPlanHeld { detail } => write!(f, "({detail})"),
        }
    }
}

/// The sessions row (`None`: no row yet), or why it could not be read; read before any tmux or
/// Herdr I/O.
pub(crate) type RowRead = Result<Option<HostedObservation>, String>;

/// The Herdr execution the row still holds: Pending, Bound or an unreadable record.
fn herdr_trace(row: &RowRead) -> Option<Option<HostedState>> {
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

pub(crate) async fn read_row(pool: Option<&PgPool>, session_key: Option<&str>) -> RowRead {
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

async fn read_planned_row(pool: Option<&PgPool>, session_key: Option<&str>) -> RowRead {
    read_row(pool, Some(session_key.ok_or("no planned session key")?)).await
}

/// Called again right before spawn, after [`refusal_before_turn`]. Admission and O readiness are
/// read only for a configured channel.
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
        true,
        ExecutionMode::Interactive,
    )
    .await
}

/// [`for_turn`], recording its judgement only for the channel's own session key.
pub async fn for_key(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: Option<&str>,
    channel_key: bool,
    mode: ExecutionMode,
) -> TurnHost {
    let execution = (true, channel_key, mode, None);
    let (host, verified_bound) = resolve(pool, provider, channel_id, session_key, execution).await;
    if channel_key && *provider != ProviderKind::Antigravity {
        // Synchronous readers of a thread's current execution read this final judgement.
        thread_host::record_judged(
            channel_id,
            provider,
            recorded_execution(&host, verified_bound),
        );
    }
    host
}

/// A thread's recorded execution is the evidence its judgement verified, not the turn's permission:
/// a refusal after its Bound row matched (`verified_bound`) keeps that pane; any other refusal, or
/// a return, forgets.
fn recorded_execution(host: &TurnHost, verified_bound: bool) -> Option<bool> {
    match host {
        TurnHost::Hosted(_) => verified_bound.then_some(true),
        TurnHost::NonTerminal | TurnHost::StreamJson => None,
        TurnHost::Refused(
            HerdrRefusal::ProviderUnsupported { .. }
            | HerdrRefusal::EndpointNotLocal { .. }
            | HerdrRefusal::AdmissionStopped { .. }
            | HerdrRefusal::OWriterNotReady
            | HerdrRefusal::ExecutorNotWired,
        ) => verified_bound.then_some(true),
        TurnHost::Refused(
            HerdrRefusal::HostUnconfigured
            | HerdrRefusal::HostedHerdrUnconfigured { .. }
            | HerdrRefusal::HostedRowUnreadable { .. }
            | HerdrRefusal::RecordedPlanHeld { .. },
        ) => None,
    }
}

#[cfg(unix)]
pub fn recorded_endpoint(channel: u64, logical_channel: u64) -> Option<HerdrLaunchEndpoint> {
    session_hosts::recorded_channel_endpoint(channel, logical_channel).map(launch_endpoint)
}

/// The turn host of `plan`'s turn. Without a recorded relay it is [`for_turn`]'s judgement; with
/// one, a configured channel is judged on the relay's capability, never as tmux.
pub async fn for_planned_turn(
    pool: Option<&PgPool>,
    plan: &crate::services::agy_acp::plan::ExecutionPlan,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: Option<&str>,
) -> TurnHost {
    let Some(recorded) = &plan.recorded else {
        return for_turn(pool, provider, channel_id, session_key).await;
    };
    let execution = (true, true, ExecutionMode::Interactive, Some(recorded));
    let (host, verified_bound) = resolve(pool, provider, channel_id, session_key, execution).await;
    thread_host::record_judged(
        channel_id,
        provider,
        recorded_execution(&host, verified_bound),
    );
    host
}

/// Reads the selected host and its current row without admission or output-writer gates.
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
    let observation = (false, false, mode, None);
    resolve(pool, provider, channel_id, session_key, observation)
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
        TurnHost::NonTerminal | TurnHost::StreamJson => true,
        #[cfg(unix)]
        TurnHost::Hosted(plan) => {
            let owner = expected_owner(provider, channel_id, session_key);
            herdr_session_start_is_cold(&plan, owner.as_ref()).await
        }
        #[cfg(not(unix))]
        TurnHost::Hosted(_) => false,
        TurnHost::Refused(_) => false,
    }
}

#[cfg(unix)]
async fn herdr_session_start_is_cold(plan: &HerdrTurnPlan, owner: Option<&HostedOwner>) -> bool {
    use crate::services::session_host::registry::CoreExecution;
    use crate::services::session_host::{HostRecovery, SocketHerdrReader, recover};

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
    if plan.host != HostKind::Herdr {
        let record = record.clone();
        let gone = move || CoreExecution::of(&record).is_some_and(|core| core.gone());
        return tokio::task::spawn_blocking(gone).await.unwrap_or(false);
    }
    let Some(reader) = SocketHerdrReader::of(record) else {
        return false;
    };
    let record = record.clone();
    tokio::task::spawn_blocking(move || recover(&record, &reader))
        .await
        .is_ok_and(|recovery| recovery == HostRecovery::Gone)
}

/// The turn host, and whether it matched the thread's Bound row at its parent's endpoint.
async fn resolve(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: Option<&str>,
    (execution, channel_key, mode, recorded): (bool, bool, ExecutionMode, Option<&RecordedStdio>),
) -> (TurnHost, bool) {
    #[cfg(unix)]
    if let Some(plan) = recorded {
        let host = match session_hosts::recorded_channel_endpoint(channel_id, plan.logical_channel)
        {
            Some(endpoint) if *provider == ProviderKind::Antigravity => {
                recorded_turn(pool, plan, provider, channel_id, session_key, endpoint).await
            }
            _ => TurnHost::Refused(HerdrRefusal::RecordedPlanHeld { detail: "endpoint" }),
        };
        return (host, false);
    }
    #[cfg(not(unix))]
    if recorded.is_some() {
        return (
            TurnHost::Refused(HerdrRefusal::RecordedPlanHeld { detail: "endpoint" }),
            false,
        );
    }
    if mode == ExecutionMode::NonTerminal && provider != &ProviderKind::Antigravity {
        let row = if session_key.is_some() {
            read_row(pool, session_key).await
        } else {
            Ok(None)
        };
        return (unconfigured_turn(provider, mode, row), false);
    }
    let facts = ThreadLaunchFacts::new(channel_id);
    let preflight = facts.preflight(Some(provider));
    let (launch, observed) = match preflight {
        Some(launch @ ThreadLaunch::Hosted { .. }) => (launch, None),
        Some(ThreadLaunch::Unconfigured) if session_key.is_none() => {
            (ThreadLaunch::Unconfigured, Some(Ok(None)))
        }
        initial => {
            let row = read_row(pool, session_key).await;
            let launch = initial
                .unwrap_or_else(|| facts.with_observation(session_key, &row).judge(provider));
            (launch, Some(row))
        }
    };
    match (launch, observed) {
        (ThreadLaunch::Hosted { endpoint, kind }, row) => {
            if *provider == ProviderKind::Antigravity
                && (!channel_key
                    || !cfg!(unix)
                    || !crate::services::agy_acp::ENABLED
                        .load(std::sync::atomic::Ordering::Relaxed))
            {
                if let Some(read) = &row {
                    if execution
                        && channel_key
                        && session_key.is_some()
                        && kind == HerdrLaunchKind::ChildFresh
                        && session_hosts::local_node().as_deref()
                            == Some(endpoint.execution_node.as_str())
                        && matches!(
                            read,
                            Ok(None)
                                | Ok(Some(HostedObservation {
                                    record: HostedRecord::Legacy,
                                    ..
                                }))
                        )
                    {
                        return (TurnHost::StreamJson, false);
                    }
                    return (
                        TurnHost::Refused(HerdrRefusal::RecordedPlanHeld {
                            detail: "thread ACP",
                        }),
                        false,
                    );
                }
                return (TurnHost::NonTerminal, false);
            }
            let verified_bound = row.is_some() && kind == HerdrLaunchKind::Bound;
            let host = configured_turn(
                pool,
                provider,
                channel_id,
                session_key,
                (endpoint, execution),
                row,
            )
            .await;
            (host, verified_bound)
        }
        (ThreadLaunch::Hold(reason), row) => {
            let refusal = match row.as_ref().and_then(herdr_trace) {
                Some(state) => HerdrRefusal::HostedHerdrUnconfigured { state },
                None => {
                    let detail = match reason {
                        HoldReason::Execution(detail) => detail,
                        reason => reason.to_string(),
                    };
                    HerdrRefusal::HostedRowUnreadable { detail }
                }
            };
            (TurnHost::Refused(refusal), false)
        }
        (ThreadLaunch::Unconfigured, Some(row)) => {
            let host = unconfigured_turn(provider, mode, row);
            (host, false)
        }
        (ThreadLaunch::Unconfigured, None) => unreachable!(),
    }
}

fn unconfigured_turn(provider: &ProviderKind, mode: ExecutionMode, row: RowRead) -> TurnHost {
    if let Some(state) = herdr_trace(&row) {
        return TurnHost::Refused(HerdrRefusal::HostedHerdrUnconfigured { state });
    }
    if mode == ExecutionMode::NonTerminal || *provider == ProviderKind::Antigravity {
        return match row {
            Err(detail) => TurnHost::Refused(HerdrRefusal::HostedRowUnreadable { detail }),
            Ok(_) => TurnHost::NonTerminal,
        };
    }
    TurnHost::Refused(HerdrRefusal::HostUnconfigured)
}

/// A checked child can keep its current Herdr pane under its parent's configured endpoint.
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
            .is_some_and(|at| at.is_at(endpoint))
}

pub async fn refusal_before_turn<F>(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: impl FnOnce() -> F,
    channel_key: bool,
    mode: ExecutionMode,
) -> Option<HerdrRefusal>
where
    F: std::future::Future<Output = Option<String>>,
{
    let key = session_key().await;
    match for_key(
        pool,
        provider,
        channel_id,
        key.as_deref(),
        channel_key,
        mode,
    )
    .await
    {
        TurnHost::NonTerminal | TurnHost::StreamJson => None,
        TurnHost::Refused(refusal) => Some(refusal),
        TurnHost::Hosted(plan) => {
            (plan.host == HostKind::Herdr).then_some(HerdrRefusal::ExecutorNotWired)
        }
    }
}

pub async fn intake_refusal_before_turn<F>(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: impl FnOnce() -> F,
) -> Option<HerdrRefusal>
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

pub async fn intake_refusal_before_turn_in_mode<F>(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: impl FnOnce() -> F,
    mode: ExecutionMode,
) -> Option<HerdrRefusal>
where
    F: std::future::Future<Output = Option<String>>,
{
    match refusal_before_turn(pool, provider, channel_id, session_key, true, mode).await {
        Some(HerdrRefusal::ExecutorNotWired) if herdr_turn_switched_on_for(provider) => None,
        judged => judged,
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static FORCED_SWITCH: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static FORCED_CODEX_SWITCH: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether a configured channel's turn of `provider` runs on Herdr; any other provider never does.
pub fn herdr_turn_switched_on_for(provider: &ProviderKind) -> bool {
    match provider {
        ProviderKind::Claude => herdr_turn_switched_on(),
        ProviderKind::Codex => {
            #[cfg(any(test, feature = "test-support"))]
            if let Some(forced) = FORCED_CODEX_SWITCH.with(std::cell::Cell::get) {
                return forced;
            }
            cfg!(unix)
                && crate::config_live_reload::current()
                    .and_then(|config| config.runtime.herdr_codex_turn_enabled)
                    .unwrap_or(false)
        }
        _ => false,
    }
}

/// Whether a configured channel's Claude turn runs on Herdr; unset or false keeps it refused.
pub fn herdr_turn_switched_on() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(forced) = FORCED_SWITCH.with(std::cell::Cell::get) {
        return forced;
    }
    cfg!(unix)
        && crate::config_live_reload::current()
            .and_then(|config| config.runtime.herdr_turn_enabled)
            .unwrap_or(false)
}

/// Stands in for the live switch on this thread until dropped.
#[cfg(any(test, feature = "test-support"))]
pub struct ForcedSwitch(Option<bool>);

#[cfg(any(test, feature = "test-support"))]
pub fn force_switch_for_test(on: Option<bool>) -> ForcedSwitch {
    ForcedSwitch(FORCED_SWITCH.with(|cell| cell.replace(on)))
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for ForcedSwitch {
    fn drop(&mut self) {
        FORCED_SWITCH.with(|cell| cell.set(self.0));
    }
}

/// Stands in for the live Codex switch on this thread until dropped.
#[cfg(any(test, feature = "test-support"))]
pub struct ForcedCodexSwitch(Option<bool>);

#[cfg(any(test, feature = "test-support"))]
pub fn force_codex_switch_for_test(on: Option<bool>) -> ForcedCodexSwitch {
    ForcedCodexSwitch(FORCED_CODEX_SWITCH.with(|cell| cell.replace(on)))
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for ForcedCodexSwitch {
    fn drop(&mut self) {
        FORCED_CODEX_SWITCH.with(|cell| cell.set(self.0));
    }
}

async fn configured_turn(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: Option<&str>,
    (endpoint, execution): (ChannelEndpoint, bool),
    observed: Option<RowRead>,
) -> TurnHost {
    match configured_plan(
        pool,
        provider,
        channel_id,
        session_key,
        (endpoint, execution),
        observed,
    )
    .await
    {
        Ok(plan) => TurnHost::Hosted(Box::new(plan)),
        Err(refusal) => TurnHost::Refused(refusal),
    }
}

async fn configured_plan(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: Option<&str>,
    (endpoint, execution): (ChannelEndpoint, bool),
    observed: Option<RowRead>,
) -> Result<HerdrTurnPlan, HerdrRefusal> {
    // Execution checks the provider switch before any read; observation never starts a turn.
    let kind = match provider {
        ProviderKind::Claude => RuntimeHandoffKind::ClaudeTui,
        ProviderKind::Codex
            if !execution
                || endpoint.host != HostKind::Herdr
                || herdr_turn_switched_on_for(provider) =>
        {
            RuntimeHandoffKind::CodexTui
        }
        _ => {
            let provider = provider.as_str().to_owned();
            return Err(HerdrRefusal::ProviderUnsupported { provider });
        }
    };
    if session_hosts::local_node().as_deref() != Some(endpoint.execution_node.as_str()) {
        let node = endpoint.execution_node;
        return Err(HerdrRefusal::EndpointNotLocal { node });
    }
    let read = match observed {
        Some(read) => read,
        None => read_planned_row(pool, session_key).await,
    };
    if herdr_trace(&read) == Some(None) {
        let detail = "hosted execution record is unreadable".into();
        return Err(HerdrRefusal::HostedRowUnreadable { detail });
    }
    let row = read.map_err(|detail| HerdrRefusal::HostedRowUnreadable { detail })?;
    let bootstrap = if execution {
        herdr_admission::check().map_err(|cause| HerdrRefusal::AdmissionStopped { cause })?;
        let ready = o_writer_ready(channel_id, kind);
        #[cfg(unix)]
        let ready = ready
            || (kind == RuntimeHandoffKind::ClaudeTui
                && (claude_missing_eligible(channel_id, session_key, row.as_ref(), &endpoint)
                    || first_child_launch(channel_id, row.as_ref(), endpoint.host)));
        if ready {
            false
        } else if kind == RuntimeHandoffKind::CodexTui
            && bootstrap_eligible(provider, channel_id, session_key, row.as_ref()).is_ok()
        {
            true
        } else {
            return Err(HerdrRefusal::OWriterNotReady);
        }
    } else {
        false
    };
    Ok(HerdrTurnPlan {
        host: endpoint.host,
        endpoint: launch_endpoint(endpoint),
        row,
        bootstrap,
    })
}

/// For a configured relay turn, checks the endpoint, local node, row readability and ownership,
/// and the admission switch. Output writer readiness is outside this check.
#[cfg(unix)]
async fn recorded_turn(
    pool: Option<&PgPool>,
    plan: &RecordedStdio,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: Option<&str>,
    endpoint: ChannelEndpoint,
) -> TurnHost {
    let held = |detail| Err(HerdrRefusal::RecordedPlanHeld { detail });
    let judged = async {
        if session_hosts::local_node().as_deref() != Some(endpoint.execution_node.as_str()) {
            let node = endpoint.execution_node;
            return Err(HerdrRefusal::EndpointNotLocal { node });
        }
        let endpoint = launch_endpoint(endpoint);
        if endpoint != plan.endpoint {
            return held("endpoint");
        }
        if plan.owner.channel_id != channel_id.to_string()
            || plan.owner.provider != provider.as_str()
        {
            return held("owner");
        }
        let read = read_planned_row(pool, session_key).await;
        if herdr_trace(&read) == Some(None) {
            let detail = "hosted execution record is unreadable".into();
            return Err(HerdrRefusal::HostedRowUnreadable { detail });
        }
        let row = read.map_err(|detail| HerdrRefusal::HostedRowUnreadable { detail })?;
        if let Some(HostedRecord::Known(record)) = row.as_ref().map(|row| &row.record)
            && record.owner != plan.owner
        {
            return held("owner");
        }
        herdr_admission::check().map_err(|cause| HerdrRefusal::AdmissionStopped { cause })?;
        Ok(HerdrTurnPlan {
            host: HostKind::Herdr,
            endpoint,
            row,
            bootstrap: false,
        })
    };
    match judged.await {
        Ok(plan) => TurnHost::Hosted(Box::new(plan)),
        Err(refusal) => TurnHost::Refused(refusal),
    }
}

/// Whether a Claude thread may launch before its own writer is ready: no execution of it took an
/// input yet. A session core's turn settles a Pending one itself before it launches.
#[cfg(unix)]
fn first_child_launch(channel: u64, row: Option<&HostedObservation>, host: HostKind) -> bool {
    use crate::services::claude::herdr_turn::unsent_child;
    use crate::services::herdr_launch::ChildLaunchPermit;
    use crate::services::tui_o::cutover::claude_thread::launch_policy;
    let thread_host::PolicyHost::Hosted {
        via_parent: Some(parent),
        ..
    } = thread_host::parent_policy(channel)
    else {
        return false;
    };
    let unsent = |record: &HostedExecution| match record.state {
        HostedState::Pending => host != HostKind::Herdr,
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
        launch_policy,
        o_writer_ready,
    )
}

#[cfg(unix)]
pub fn claude_missing_eligible(
    channel: u64,
    session_key: Option<&str>,
    row: Option<&HostedObservation>,
    endpoint: &ChannelEndpoint,
) -> bool {
    use crate::services::claude::herdr_turn::handoff;
    let Some(HostedRecord::Known(record)) = row.map(|observed| &observed.record) else {
        return false;
    };
    let admits: fn(u64, &str, &str) -> bool = match &record.location {
        Some(at) if at.is_at(endpoint) || record.ended_on_another_host(endpoint.host) => {
            handoff::missing_writer_admits
        }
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

/// Whether the pin-blocked canary can start a Herdr turn: this host owns the writer claim,
/// the O store is seeded, the old pane is vacant, and this owner's Retired row has no hold.
fn bootstrap_eligible(
    provider: &ProviderKind,
    channel: u64,
    session_key: Option<&str>,
    row: Option<&HostedObservation>,
) -> Result<(), &'static str> {
    let pin = herdr_bootstrap_pin(channel)?;
    let Some(HostedRecord::Known(record)) = row.map(|observed| &observed.record) else {
        return Err("row_not_known");
    };
    if record.state != HostedState::Retired {
        return Err("row_not_retired");
    }
    if record.owner.logical_key != CANARY_TMUX
        || expected_owner(provider, channel, session_key).as_ref() != Some(&record.owner)
    {
        return Err("owner_differs");
    }
    if record.execution_nonce == pin {
        return Err("row_is_pin");
    }
    // A withheld listing of this very execution is what a failed marker write leaves behind.
    match crate::services::tui_prompt_dedupe::herdr_listing(CANARY_TMUX) {
        None => {}
        Some((listed, false)) if listed == record.execution_nonce => {}
        Some(_) => return Err("listing_differs"),
    }
    if !hold_released(&record.execution_nonce) {
        return Err("retired_hold");
    }
    if !o_bootstrap_base(channel, RuntimeHandoffKind::CodexTui) {
        return Err("o_not_seeded");
    }
    writer_refusal(channel).map_or(Ok(()), Err)
}

/// The owner a turn under `session_key` would write, as the Codex Herdr turn builds it.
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

#[cfg(unix)]
pub(crate) fn owns_recorded_runtime(owner: &HostedOwner) -> bool {
    runtime_owner_scope().is_some_and(|(node, root)| {
        owner.owner_node == node && std::path::Path::new(&owner.runtime_root) == root
    })
}

#[cfg(unix)]
fn hold_released(nonce: &str) -> bool {
    crate::services::claude::herdr_turn::input_held(nonce) == Ok(false)
}

#[cfg(not(unix))]
fn hold_released(_nonce: &str) -> bool {
    false
}

/// Whether a front held on `channel` is watched for the canary bootstrap.
pub fn bootstrap_watched(provider: &ProviderKind, channel: u64) -> bool {
    *provider == ProviderKind::Codex
        && crate::services::herdr_launch::herdr_canary(channel)
        && herdr_turn_switched_on_for(provider)
}

/// One read of a held canary front's cause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeldLook {
    /// The turn host would now plan the turn, or the channel left the bootstrap path.
    Ready,
    /// The writer is not ready and no bootstrap may start.
    Wait,
    /// The row or the admission switch could not be read.
    Unread,
}

/// The turn host's own judgement for a held front; the row is not read while the pin, the vacant
/// pane or the live actor already refuse.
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
        && (herdr_bootstrap_pin(channel).is_err() || writer_refusal(channel).is_some())
    {
        return HeldLook::Wait;
    }
    match for_turn(pool, provider, channel, session_key).await {
        TurnHost::Refused(HerdrRefusal::OWriterNotReady) => HeldLook::Wait,
        TurnHost::Refused(
            HerdrRefusal::HostedRowUnreadable { .. } | HerdrRefusal::AdmissionStopped { .. },
        ) => HeldLook::Unread,
        _ => HeldLook::Ready,
    }
}

/// The launch endpoint a channel's configured Herdr endpoint names.
pub(crate) fn seed_child(
    context: &crate::services::tui_prompt_dedupe::binding_context::BindingContext,
    channel: u64,
    endpoint: &HerdrLaunchEndpoint,
) {
    if context.channel_id == Some(channel)
        && let Some(provider) = ProviderKind::from_str(&context.provider)
        && let Some(parent) = context.thread_parent()
        && matches!(thread_host::parent_policy(channel),thread_host::PolicyHost::Hosted{via_parent:Some(id),..} if id==parent)
        && let Some(route) = thread_host::reattach_route(channel)
        && launch_endpoint(route.endpoint.clone()) == *endpoint
    {
        thread_host::record_reconnected(channel, &provider, route);
    }
}

pub fn launch_endpoint(endpoint: ChannelEndpoint) -> HerdrLaunchEndpoint {
    HerdrLaunchEndpoint {
        execution_node: endpoint.execution_node,
        config_key: endpoint.key,
        socket_addr: endpoint.socket_path.display().to_string(),
        herdr_session: endpoint.herdr_session,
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
        TurnHost::NonTerminal | TurnHost::StreamJson => true,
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
                            && (record.location.is_none()
                                || plan.places(record)
                                || record.ended_on_another_host(plan.host))
                    }
                    HostedRecord::Legacy => true,
                    _ => false,
                }
            }
            _ => false,
        },
        TurnHost::NonTerminal | TurnHost::StreamJson => herdr_trace(&Ok(row)).is_none(),
        TurnHost::Refused(_) => false,
    }
}
