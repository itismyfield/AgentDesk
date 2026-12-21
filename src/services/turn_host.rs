use sqlx::PgPool;

use crate::config::session_hosts::{self, ChannelEndpoint};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedLookup, HostedLookupKey, HostedObservation, HostedOwner,
    HostedRecord, HostedState, load_hosted_execution_pg,
};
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
use crate::services::tui_prompt_dedupe::clear_relaunch::herdr_bootstrap;

#[derive(Debug)]
pub enum TurnHost {
    /// The existing path, unchanged.
    Tmux,
    StreamJson,
    Herdr(Box<HerdrTurnPlan>),
    /// The channel left Herdr while its local Claude execution still holds the row, or has not
    /// finished moving back: that execution ends and its session returns to tmux first.
    Return(Box<ReturnPlan>),
    Refused(HerdrRefusal),
}

#[derive(Debug)]
pub struct ReturnPlan {
    pub row: HostedObservation,
    pub record: HostedExecution,
}

#[derive(Debug)]
pub struct HerdrTurnPlan {
    pub endpoint: HerdrLaunchEndpoint,
    /// `None` while the channel has no sessions row yet.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub row: Option<HostedObservation>,
    /// The retired canary's launch its blocked writer waits for; the launch reads the old pane's
    /// vacancy again before its Pending row.
    pub bootstrap: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HerdrRefusal {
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
            Self::OWriterNotReady | Self::ExecutorNotWired => Ok(()),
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

/// A Bound Claude execution on this node, or a retired one whose move back is unfinished: its
/// marker still names Herdr or this process still lists it there. Pending rows are not.
fn return_plan(provider: &ProviderKind, row: &RowRead) -> Option<ReturnPlan> {
    let Ok(Some(observed)) = row else {
        return None;
    };
    let HostedRecord::Known(record) = &observed.record else {
        return None;
    };
    let local = session_hosts::local_node();
    let at = record.location.as_ref()?;
    let ours = *provider == ProviderKind::Claude
        && record.owner.provider == "claude"
        && local.as_deref() == Some(at.execution_node.as_str());
    let due = match record.state {
        HostedState::Bound => true,
        HostedState::Retired => !returned(&record.owner.logical_key, &record.execution_nonce),
        HostedState::Pending => false,
    };
    let (row, record) = (observed.clone(), record.clone());
    (ours && due).then_some(ReturnPlan { row, record })
}

/// Whether execution `nonce`'s session finished moving back: its marker names tmux and this
/// process no longer lists it as a Herdr pane.
#[cfg(unix)]
pub(crate) fn returned(logical: &str, nonce: &str) -> bool {
    crate::services::claude::host_gate::tmux_marked(logical)
        && crate::services::tui_prompt_dedupe::herdr_listed_execution(logical).as_deref()
            != Some(nonce)
}

#[cfg(not(unix))]
pub(crate) fn returned(_logical: &str, _nonce: &str) -> bool {
    true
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
    for_key(pool, provider, channel_id, session_key, true).await
}

/// [`for_turn`], recording its judgement only for the channel's own session key.
pub async fn for_key(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: Option<&str>,
    channel_key: bool,
) -> TurnHost {
    let execution = (true, channel_key, None);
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
        TurnHost::Herdr(_) => verified_bound.then_some(true),
        TurnHost::Tmux | TurnHost::StreamJson => None,
        TurnHost::Refused(
            HerdrRefusal::ProviderUnsupported { .. }
            | HerdrRefusal::EndpointNotLocal { .. }
            | HerdrRefusal::AdmissionStopped { .. }
            | HerdrRefusal::OWriterNotReady
            | HerdrRefusal::ExecutorNotWired,
        ) => verified_bound.then_some(true),
        TurnHost::Refused(
            HerdrRefusal::HostedHerdrUnconfigured { .. }
            | HerdrRefusal::HostedRowUnreadable { .. }
            | HerdrRefusal::RecordedPlanHeld { .. },
        )
        | TurnHost::Return(_) => None,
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
    let execution = (true, true, Some(recorded));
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
    let observation = (false, false, None);
    resolve(pool, provider, channel_id, session_key, observation)
        .await
        .0
}

/// Whether the session strategy can report a cold resume. This observation grants no launch
/// authority. The legacy driver keeps its `has-session` answer, including probe failures.
pub async fn session_start_is_cold(
    pool: &PgPool,
    provider: &ProviderKind,
    channel_id: u64,
    (session_key, session_name): (Option<&str>, Option<&str>),
) -> bool {
    match for_observation(Some(pool), provider, channel_id, session_key).await {
        TurnHost::StreamJson => true,
        TurnHost::Tmux | TurnHost::Return(_) => {
            let Some(name) = session_name.filter(|name| !name.trim().is_empty()) else {
                return true;
            };
            let name = name.to_owned();
            use crate::services::session_host::legacy_collapse::tmux_present_bool;
            tokio::task::spawn_blocking(move || tmux_present_bool(&name))
                .await
                .is_ok_and(|present| !present)
        }
        #[cfg(unix)]
        TurnHost::Herdr(plan) => {
            let owner = expected_owner(provider, channel_id, session_key);
            herdr_session_start_is_cold(&plan, owner.as_ref()).await
        }
        #[cfg(not(unix))]
        TurnHost::Herdr(_) => false,
        TurnHost::Refused(_) => false,
    }
}

#[cfg(unix)]
async fn herdr_session_start_is_cold(plan: &HerdrTurnPlan, owner: Option<&HostedOwner>) -> bool {
    use crate::services::session_host::{
        HostKind, HostRecover, HostRecovery, SocketHerdrReader, host_for,
    };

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
    let endpoint = &plan.endpoint;
    let on_endpoint = record.location.as_ref().is_some_and(|at| {
        at.execution_node == endpoint.execution_node
            && at.endpoint_config_key == endpoint.config_key
            && at.socket_addr == endpoint.socket_addr
            && at.named_session == endpoint.herdr_session
    });
    let Some(reader) = on_endpoint.then(|| SocketHerdrReader::of(record)).flatten() else {
        return false;
    };
    let record = record.clone();
    tokio::task::spawn_blocking(move || {
        host_for(HostKind::Herdr).recover(HostRecover::herdr(&record, &reader))
    })
    .await
    .is_ok_and(|recovery| recovery == HostRecovery::Gone)
}

/// The turn host, and whether it matched the thread's Bound row at its parent's endpoint.
async fn resolve(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: Option<&str>,
    (execution, channel_key, recorded): (bool, bool, Option<&RecordedStdio>),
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
    let facts = ThreadLaunchFacts::new(channel_id);
    let preflight = facts.preflight(Some(provider));
    let (launch, observed) = match preflight {
        Some(launch @ ThreadLaunch::Herdr { .. }) => (launch, None),
        initial => {
            let row = read_row(pool, session_key).await;
            let launch = initial
                .unwrap_or_else(|| facts.with_observation(session_key, &row).judge(provider));
            (launch, Some(row))
        }
    };
    match (launch, observed) {
        (ThreadLaunch::Herdr { endpoint, kind }, row) => {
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
                return (TurnHost::Tmux, false);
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
        (ThreadLaunch::Tmux, Some(row)) => {
            if let Some(plan) = return_plan(provider, &row) {
                return (TurnHost::Return(Box::new(plan)), false);
            }
            let host = herdr_trace(&row).map_or(TurnHost::Tmux, |state| {
                TurnHost::Refused(HerdrRefusal::HostedHerdrUnconfigured { state })
            });
            (host, false)
        }
        (ThreadLaunch::Tmux, None) => unreachable!(),
    }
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
            .is_some_and(|location| thread_location_matches(location, endpoint))
}

pub(crate) fn thread_location_matches(
    location: &HostedLocation,
    endpoint: &ChannelEndpoint,
) -> bool {
    location.endpoint_config_key == endpoint.key
        && location.execution_node == endpoint.execution_node
        && location.socket_addr == endpoint.socket_path.to_string_lossy()
        && location.named_session == endpoint.herdr_session
}

/// Before resetting, reconciling or clearing a turn, refuse a configured Herdr session.
/// An unconfigured channel passes without I/O. `channel_key` as in [`for_key`].
pub async fn refusal_before_turn<F>(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: impl FnOnce() -> F,
    channel_key: bool,
) -> Option<HerdrRefusal>
where
    F: std::future::Future<Output = Option<String>>,
{
    if !ThreadLaunchFacts::new(channel_id).needs_turn_key() {
        return None;
    }
    let key = session_key().await;
    match for_key(pool, provider, channel_id, key.as_deref(), channel_key).await {
        TurnHost::Tmux | TurnHost::StreamJson => None,
        TurnHost::Refused(refusal) => Some(refusal),
        TurnHost::Herdr(_) => Some(HerdrRefusal::ExecutorNotWired),
        TurnHost::Return(_) => None,
    }
}

/// The intake's first judgement: a configured turn only the missing executor refused passes while
/// its provider's Herdr switch is on.
pub async fn intake_refusal_before_turn<F>(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: impl FnOnce() -> F,
) -> Option<HerdrRefusal>
where
    F: std::future::Future<Output = Option<String>>,
{
    match refusal_before_turn(pool, provider, channel_id, session_key, true).await {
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
        Ok(plan) => TurnHost::Herdr(Box::new(plan)),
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
        ProviderKind::Codex if !execution || herdr_turn_switched_on_for(provider) => {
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
                    || matches!(thread_host::parent_policy(channel_id), thread_host::PolicyHost::Herdr {via_parent:Some(parent), ..} if crate::services::herdr_launch::ChildLaunchPermit::eligible(channel_id,parent,execution,&Ok(row.clone()),crate::services::tui_o::cutover::claude_thread::launch_policy,o_writer_ready))));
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
    let endpoint = launch_endpoint(endpoint);
    Ok(HerdrTurnPlan {
        endpoint,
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
            endpoint,
            row,
            bootstrap: false,
        })
    };
    match judged.await {
        Ok(plan) => TurnHost::Herdr(Box::new(plan)),
        Err(refusal) => TurnHost::Refused(refusal),
    }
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
        Some(at) if at.host == "herdr" && thread_location_matches(at, endpoint) => {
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
    let pin = herdr_bootstrap::local_eligible(channel)?;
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
pub(crate) fn expected_owner(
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
        && (herdr_bootstrap::local_eligible(channel).is_err() || writer_refusal(channel).is_some())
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
        && matches!(thread_host::parent_policy(channel),thread_host::PolicyHost::Herdr{via_parent:Some(id),..} if id==parent)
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

pub fn permits_cold_dispatch(host: &TurnHost, tmux_missing: bool) -> bool {
    use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
    if !tmux_missing {
        return false;
    }
    match host {
        TurnHost::Herdr(plan) => plan.row.as_ref().is_none_or(|row| match &row.record {
            HostedRecord::Legacy => true,
            HostedRecord::Known(record) => record.state == HostedState::Retired,
            HostedRecord::Unknown(_) => false,
        }),
        TurnHost::Tmux | TurnHost::StreamJson => true,
        TurnHost::Return(plan) => plan.record.state == HostedState::Retired,
        TurnHost::Refused(_) => false,
    }
}
