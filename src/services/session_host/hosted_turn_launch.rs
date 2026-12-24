//! One turn on whichever host runs the channel's session. On a session core this creates that
//! session, types each prompt into it and reads whether a new session's first one began a turn; how
//! a provider is prepared, attached and read back is shared with the Herdr executors.

use std::cell::RefCell;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::Sender;

use sqlx::PgPool;
use tokio::runtime::Handle;

use super::event_stream::{FirstInput, FirstSubmitOutcome};
use super::registry::{self, CoreExecution, core_host, live_process};
use super::thread_host::{
    PolicyHost, begin_switch, end_switch, herdr_parent, install_choices, parent_policy, switching,
};
use super::traits::InteractiveSessionHost;
use super::{
    CreateError, CreateSpec, HostError, HostKind, HostLiveness, HostMutation, HostSessionRef,
    HostStatusObservation, Osc7501State, SubmitAck,
};
use crate::config::session_hosts::boot::{local_cores, local_node};
use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
use crate::db::dispatched_sessions::hosted_execution::{
    ExpectedExecution, HostedCasOutcome, HostedExecution, HostedLocation, HostedLookup,
    HostedObservation, HostedOwner, HostedRecord, HostedState, ProcessStamp, list_local_rows_pg,
    record_launch_evidence_pg,
};
use crate::domain::retry_wait::RetryCause;
use crate::services::agent_protocol::StreamMessage;
use crate::services::claude::herdr_stop_restored::clear_settled;
use crate::services::claude::herdr_turn::first_input::{
    Notice, Written, before_payload, run_input,
};
use crate::services::claude::herdr_turn::{
    Attached, HerdrTurn, HerdrTurnPorts, Seat, attach, bound_source, dispatch, handoff,
    is_turn_prompt, load, retry_probe, start_logged,
};
use crate::services::claude_tui::guarded_outcome::SubmissionError;
use crate::services::claude_tui::host_input::{
    HerdrTrust, HostedPane, InputRefusal, InputRun, PlanRun, StopCause,
};
use crate::services::claude_tui::input::{EffectPhase, PreparationHold};
use crate::services::claude_tui::owner_input::{Lineage, first_key_held};
use crate::services::codex::herdr_turn::{
    self as codex_turn, CodexHerdrPorts, CodexHerdrTurn, CodexSeat, hook_logged, verified_start,
};
use crate::services::codex_tui::input::{TuiInputAction, submission::plan_text};
use crate::services::discord::runtime_store::channel_prefs::{save_terminal, terminals};
use crate::services::herdr_launch::{
    ChildLaunchPlan, HerdrLaunch, HerdrLaunchEndpoint, HerdrLaunchError, HerdrLaunchOutcome,
    Prepare, Reserved, ResumePreparation, Start, reserve_alone, retire::Scope, retire_own_pending,
    retire_unsent, unplaced::launch_in_flight,
};
use crate::services::platform::merged_runtime_path;
use crate::services::provider::{CancelToken, ProviderKind, cancel_requested};
use crate::services::tui_prompt_dedupe::binding_context::execution_context;
use crate::services::turn_host::HerdrTurnPlan;

/// One Claude turn on the host `kind` its plan names.
pub fn claude(
    turn: HerdrTurn<'_>,
    kind: HostKind,
    child: Option<ChildLaunchPlan>,
    ports: &dyn HerdrTurnPorts,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    if kind == HostKind::Herdr {
        return dispatch::execute_planned(turn, child, ports, sender);
    }
    let (owner, endpoint) = (turn.owner.clone(), turn.endpoint.clone());
    let place = Place::new(turn.pool, (turn.channel_id, &owner), (kind, &endpoint))?;
    let source = |turn: &HerdrTurn<'_>, runtime: &Handle, child: Option<ChildLaunchPlan>| {
        let launch = |turn: &HerdrTurn<'_>, child| {
            let (child, start) = (turn.launch_child(child)?, place.starter()?);
            let attached = handoff::launch_on(turn, runtime, ports, child, &*start)?;
            Ok((attached, Lineage::Created))
        };
        let Some(record) = place.running(turn.row)? else {
            return launch(turn, child);
        };
        if record.state == HostedState::Bound {
            return Ok((bound_source(turn, ports, record)?, Lineage::Existing));
        }
        if place.earlier(record)?.is_none() {
            let plan = HerdrTurnPlan {
                host: kind,
                endpoint: turn.endpoint.clone(),
                row: Some(place.row(record)?),
                bootstrap: false,
            };
            let row = plan.row.as_ref();
            let child = turn.plan_child(&plan, row.and_then(HostedObservation::session_key))?;
            let turn = HerdrTurn {
                row: row.map(|row| &row.record),
                force_fresh: turn.force_fresh || child.is_some(),
                ..turn.clone()
            };
            return launch(&turn, child);
        }
        let nonce = record.execution_nonce.clone();
        let session = execution_context("claude", &nonce)?
            .expected_native_session_id
            .ok_or("the pending launch named no session")?;
        if !start_logged(turn.channel_id, &owner.logical_key, &nonce, &session) {
            let detail = format!("session {session} runs but logged no start yet");
            let cause = RetryCause::PendingUnstarted { nonce };
            return Err(retry_probe::refused(turn, &session, cause, &detail));
        }
        let attached = attach(turn, runtime, ports, &nonce, (&session, false))?;
        Ok((attached, Lineage::PendingAttached { nonce }))
    };
    let ran = dispatch::execute_on::<CoreExecution>(turn, child, ports, sender, source);
    place.settle();
    ran
}

/// One Codex turn on the host `kind` its plan names.
pub fn codex(
    turn: CodexHerdrTurn<'_>,
    kind: HostKind,
    child: Option<ChildLaunchPlan>,
    ports: &dyn CodexHerdrPorts,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    if kind == HostKind::Herdr {
        return codex_turn::execute_planned(turn, child, ports, sender);
    }
    let (owner, endpoint) = (turn.owner.clone(), turn.endpoint.clone());
    let place = Place::new(turn.pool, (turn.channel_id, &owner), (kind, &endpoint))?;
    place.running(turn.row)?;
    let pending = |turn: &CodexHerdrTurn<'_>, record: &HostedExecution, _: codex_turn::Kept<'_>| {
        let Some(core) = place.earlier(record)? else {
            return Ok(false);
        };
        let nonce = &record.execution_nonce;
        if hook_logged(turn.channel_id, &owner.logical_key, nonce)? {
            let (source, _) = verified_start(turn.channel_id, &owner.logical_key, nonce)?;
            let bound = ports.attach(&owner, record, &source, &|| core.confirmed())?;
            return Err(format!(
                "codex execution {nonce} already took a prompt; bound now: {bound}"
            ));
        }
        if matches!(core.host().observe_status(core.session()),
            HostStatusObservation::Reported(now) if now.state == Osc7501State::Working)
        {
            return Err(format!("codex execution {nonce} works but sent no hook"));
        }
        core.close().map_err(|why| format!("{nonce}: {why:?}"))?;
        place.retire(record)?;
        Ok(false)
    };
    let launcher = || place.starter();
    let ran =
        codex_turn::execute_on::<CoreExecution>(turn, child, ports, sender, &launcher, &pending);
    place.settle();
    ran
}

/// Installs the saved `/terminal` choices at boot. A live session on another core than its channel
/// would choose came from a switch that was not saved yet, which goes on.
pub async fn restore_choices(pool: &PgPool) -> Result<(), String> {
    let cores: Vec<_> = local_cores().iter().map(|core| core.host).collect();
    let Some(node) = local_node().filter(|_| !cores.is_empty()) else {
        return Ok(());
    };
    install_choices(terminals(pool).await?);
    for row in list_local_rows_pg(pool, &node, &cores, &["pending", "bound"]).await? {
        let HostedRecord::Known(record) = &row.record else {
            continue;
        };
        let at = record.location.as_ref();
        let host = at.and_then(|at| HostKind::from_persisted(&at.host));
        let (Some(host), Ok(channel)) = (host, record.owner.channel_id.parse()) else {
            continue;
        };
        let elsewhere = match parent_policy(channel) {
            PolicyHost::Hosted { endpoint, .. } => endpoint.host != host,
            PolicyHost::Unconfigured => true,
            PolicyHost::Unknown(_) => false,
        };
        if elsewhere {
            begin_switch(channel, host);
        }
    }
    Ok(())
}

/// Where a channel's turns run: session core `kind` at its configured endpoint.
#[derive(Clone)]
struct Place<'a> {
    pool: &'a PgPool,
    channel: u64,
    owner: &'a HostedOwner,
    kind: HostKind,
    endpoint: &'a HerdrLaunchEndpoint,
    runtime: Handle,
}

/// What a create left behind.
enum Made {
    Runs(String, ProcessStamp),
    /// Nothing runs for it, and nothing will.
    Nothing(String),
    Unknown(String),
}

impl<'a> Place<'a> {
    fn new(
        pool: &'a PgPool,
        (channel, owner): (u64, &'a HostedOwner),
        (kind, endpoint): (HostKind, &'a HerdrLaunchEndpoint),
    ) -> Result<Self, String> {
        Ok(Self {
            pool,
            channel,
            owner,
            kind,
            endpoint,
            runtime: Handle::try_current().map_err(|error| error.to_string())?,
        })
    }

    fn host(&self) -> Result<Box<dyn InteractiveSessionHost>, String> {
        core_host(self.kind, Path::new(&self.endpoint.socket_addr))?
            .ok_or_else(|| format!("{} is not a session core", self.kind.as_str()))
    }

    fn location(&self, handle: String) -> HostedLocation {
        HostedLocation {
            host: self.kind.as_str().to_owned(),
            execution_node: self.endpoint.execution_node.clone(),
            endpoint_config_key: self.endpoint.config_key.clone(),
            socket_addr: self.endpoint.socket_addr.clone(),
            named_session: self.endpoint.herdr_session.clone(),
            pane_id: handle,
        }
    }

    /// The Pending or Bound execution of `row`; one that another host still holds is refused.
    fn running<'r>(
        &self,
        row: Option<&'r HostedRecord>,
    ) -> Result<Option<&'r HostedExecution>, String> {
        let Some(HostedRecord::Known(record)) = row else {
            return Ok(None);
        };
        if record.state == HostedState::Retired {
            return Ok(None);
        }
        match &record.location {
            Some(at) if *at != self.location(at.pane_id.clone()) => Err(format!(
                "the channel's session still runs on {}; /terminal moves it",
                at.host
            )),
            _ => Ok(Some(record)),
        }
    }

    /// Starts executions here; the host is found before anything is retired for them.
    fn starter(&self) -> Result<Box<Start<'a>>, String> {
        let (place, host) = (self.clone(), Arc::from(self.host()?));
        Ok(Box::new(move |launch, prepare, resume| {
            let created = place.create(Arc::clone(&host), launch, prepare, resume);
            place.runtime.block_on(created)
        }))
    }

    async fn create(
        &self,
        host: Arc<dyn InteractiveSessionHost>,
        launch: HerdrLaunch,
        prepare: Prepare<'_>,
        resume: Option<ResumePreparation>,
    ) -> Result<HerdrLaunchOutcome, HerdrLaunchError> {
        let parent =
            herdr_parent(self.channel).map_err(|why| HerdrLaunchError::NotSent(why.into()))?;
        let labels = [
            ("adk_provider", Some(self.owner.provider.clone())),
            ("adk_channel", Some(self.owner.channel_id.clone())),
            ("adk_logical", Some(self.owner.logical_key.clone())),
            ("adk_parent", parent.map(|parent| parent.to_string())),
        ];
        let labels: Vec<_> = (labels.into_iter())
            .filter_map(|(name, value)| Some((name, value?)))
            .collect();
        let reserved = reserve_alone(self.pool, launch, prepare, resume, self.kind).await?;
        let Reserved {
            command,
            in_flight,
            checked,
            ..
        } = reserved;
        let nonce = in_flight.nonce().to_owned();
        let (flight, name) = (Arc::clone(&in_flight), self.endpoint.herdr_session.clone());
        let made = tokio::task::spawn_blocking(move || {
            let _permit = match checked.begin_effect() {
                Ok(permit) => permit,
                Err(why) => return Made::Nothing(why),
            };
            let program = format!("exec {}", command.command);
            let path = merged_runtime_path().map(|path| ("PATH".to_owned(), path));
            make(
                host.as_ref(),
                &CreateSpec {
                    host_name: &name,
                    cwd: &command.cwd,
                    argv: &["/bin/sh".into(), "-c".into(), program],
                    env: path.as_slice(),
                    idempotency_key: flight.nonce(),
                    labels: &labels,
                },
            )
        });
        let unclear = |detail: String| {
            Ok(HerdrLaunchOutcome::Indeterminate {
                execution_nonce: nonce.clone(),
                detail,
            })
        };
        let (handle, process) = match made.await {
            Ok(Made::Runs(handle, process)) => (handle, process),
            Ok(Made::Nothing(why)) => {
                let owner = (self.owner, SessionIdentityKind::DiscordChannel);
                let error = HerdrLaunchError::NotSent(why);
                return Err(retire_unsent(self.pool, owner, &nonce, error).await);
            }
            Ok(Made::Unknown(why)) => return unclear(why),
            Err(error) => return unclear(error.to_string()),
        };
        let HostedLookup::Found(row) = load(self.pool, self.owner).await else {
            return unclear(format!("session {handle}: its row is unreadable"));
        };
        let location = self.location(handle);
        let expected = ExpectedExecution {
            binding_provider: self.owner.provider.clone(),
            binding_nonce: nonce.clone(),
            root: process.clone(),
            provider_process: process,
            provenance: "created by this launch".into(),
        };
        let at = location.clone();
        let recorded =
            record_launch_evidence_pg(self.pool, &row, self.owner, &nonce, at, expected).await;
        if recorded != Ok(HostedCasOutcome::Written) {
            return unclear(format!(
                "session {} not recorded: {recorded:?}",
                location.pane_id
            ));
        }
        Ok(HerdrLaunchOutcome::Launched {
            execution_nonce: nonce,
            location,
            evidence: Ok(()),
        })
    }

    /// The session Pending `record` still runs. One that ended, and one created without being
    /// recorded, which took no input and is closed here, leave a retired row.
    fn earlier(&self, record: &HostedExecution) -> Result<Option<CoreExecution>, String> {
        if record.location.is_none() {
            self.end_unrecorded(record)?;
            return Ok(None);
        }
        let nonce = &record.execution_nonce;
        let core = CoreExecution::of(record).ok_or("the session's host is not on this node")?;
        match core.liveness() {
            HostLiveness::Live => Ok(Some(core)),
            HostLiveness::DeadOrAbsent => self.retire(record).map(|()| None),
            HostLiveness::ProbeError => Err(format!("the host did not answer for {nonce}")),
        }
    }

    fn end_unrecorded(&self, record: &HostedExecution) -> Result<(), String> {
        let nonce = &record.execution_nonce;
        if launch_in_flight(nonce) {
            return Err(format!("launch {nonce} is still being created"));
        }
        let sought = CreateSpec {
            host_name: &self.endpoint.herdr_session,
            cwd: Path::new("/"),
            argv: &[],
            env: &[],
            idempotency_key: nonce,
            labels: &[],
        };
        let found = self.host()?.find_by_idempotency_key(&sought);
        if let Some(found) = found.map_err(|error| format!("launch {nonce}: {error:?}"))? {
            let placed = HostedExecution {
                location: Some(self.location(found.handle)),
                ..record.clone()
            };
            let core = CoreExecution::of(&placed).ok_or("the host is not on this node")?;
            core.close()
                .map_err(|why| format!("launch {nonce}: {why:?}"))?;
        }
        let retired = retire_own_pending(self.pool, self.owner, nonce, None);
        match self.runtime.block_on(retired)? {
            HostedCasOutcome::Written => Ok(()),
            HostedCasOutcome::Stale => Err(format!("launch {nonce} changed as it was retired")),
        }
    }

    /// The channel's row while it still holds the execution of `record`.
    fn row(&self, record: &HostedExecution) -> Result<HostedObservation, String> {
        match self.runtime.block_on(load(self.pool, self.owner)) {
            HostedLookup::Found(row)
                if matches!(&row.record, HostedRecord::Known(now)
                    if now.execution_nonce == record.execution_nonce) =>
            {
                Ok(row)
            }
            _ => Err(format!("the row of {} moved on", record.execution_nonce)),
        }
    }

    fn retire(&self, record: &HostedExecution) -> Result<(), String> {
        let row = self.row(record)?;
        let retired = registry::retire(self.pool, &row, Scope::Ended);
        self.runtime
            .block_on(retired)
            .map(drop)
            .map_err(|why| format!("{} not retired: {why:?}", record.execution_nonce))
    }

    /// Settles the row a turn left: a Pending execution that ended is retired, and a switch to
    /// this host is saved once its session is bound or dropped once it ended.
    fn settle(&self) {
        let read = self.runtime.block_on(load(self.pool, self.owner));
        let HostedLookup::Found(row) = read else {
            return;
        };
        let HostedRecord::Known(record) = &row.record else {
            return;
        };
        let mut state = record.state;
        if state == HostedState::Pending
            && CoreExecution::of(record).is_some_and(|core| core.gone())
        {
            let retired = registry::retire(self.pool, &row, Scope::Ended);
            match self.runtime.block_on(retired) {
                Ok(_) => state = HostedState::Retired,
                Err(why) => tracing::warn!(channel = self.channel, ?why, "ended session kept"),
            }
        }
        if switching(self.channel) != Some(self.kind) {
            return;
        }
        match state {
            HostedState::Pending => {}
            HostedState::Retired => end_switch(self.channel, false),
            HostedState::Bound => {
                let saved = save_terminal(self.pool, self.channel, self.kind);
                match self.runtime.block_on(saved) {
                    Ok(()) => end_switch(self.channel, true),
                    Err(error) => {
                        tracing::warn!(channel = self.channel, error, "terminal choice not saved");
                    }
                }
            }
        }
    }
}

/// Creates one session; an unclear create that left none to find may still make one.
fn make(host: &dyn InteractiveSessionHost, spec: &CreateSpec<'_>) -> Made {
    let session = match host.create(spec) {
        Ok(session) => session,
        Err(CreateError::Indeterminate(why)) => match host.find_by_idempotency_key(spec) {
            Ok(Some(session)) => session,
            other => return Made::Unknown(format!("{why}; looked for it again: {other:?}")),
        },
        Err(refused) => return Made::Nothing(format!("{refused:?}")),
    };
    let at = HostSessionRef {
        kind: host.kind(),
        name: &session.handle,
    };
    match live_process(host, at) {
        Ok(Some(process)) => Made::Runs(session.handle, process),
        Ok(None) => Made::Nothing("the program ended as it started".into()),
        Err(error) => Made::Unknown(format!("session {}: {error:?}", session.handle)),
    }
}

impl HostedPane for CoreExecution {
    fn host(&self) -> &'static str {
        self.session().kind.as_str()
    }

    fn alive(&self) -> bool {
        self.liveness() == HostLiveness::Live
    }

    fn present(&self) -> bool {
        !self.gone()
    }

    fn paste(&self, _: &ProviderKind, frame: &str) -> InputRun {
        typed(self.submit(frame))
    }
}

impl Seat for CoreExecution {
    fn of(record: &HostedExecution) -> Result<Self, String> {
        Self::of(record).ok_or_else(|| "the session's host is not on this node".into())
    }

    fn confirmed(&self) -> bool {
        self.alive()
    }

    fn gone(&self) -> bool {
        self.gone()
    }

    fn answer_trust(
        &self,
        trust: &mut HerdrTrust,
        cancel: Option<&CancelToken>,
    ) -> Result<(), String> {
        let capture = || self.host().capture_screen(self.session(), 80).ok();
        trust.poll_with(capture, |key| {
            if cancel_requested(cancel) {
                return Err("cancelled during workspace trust".into());
            }
            match self.press(&[key]) {
                Ok(HostMutation::Confirmed) => Ok(true),
                Ok(HostMutation::Refused(_)) | Err(_) => Ok(false),
                Ok(HostMutation::Indeterminate(why)) => Err(why),
            }
        })
    }

    fn write(
        (logical, cancel): (&str, Option<&CancelToken>),
        (attached, first): (Attached<Self>, bool),
        prompt: &str,
        sender: &Sender<StreamMessage>,
        _: Option<&Notice>,
    ) -> Written<Self> {
        let lost = RefCell::new(None);
        let ran = run_input(
            (logical, cancel),
            attached,
            sender,
            |attached, before, _| {
                let core = &attached.target;
                if !first {
                    clear_settled(&attached.transcript, core);
                    return typed(core.submit(prompt));
                }
                let recorded = || prompt_recorded(&attached.transcript, before);
                first_prompt(core, cancel, &recorded, prompt).unwrap_or_else(|why| {
                    lost.replace(Some(why));
                    InputRun::Refused(InputRefusal::Unknown)
                })
            },
        )?;
        let Some((run, submitted)) = ran else {
            return Ok(None);
        };
        if let Some(why) = lost.into_inner() {
            return Err(undelivered(logical, why));
        }
        match run {
            InputRun::Applied => {
                crate::logging::intake_timing::mark(crate::logging::intake_timing::Stage::Applied);
                Ok(Some(submitted))
            }
            InputRun::Indeterminate { .. } => Err(SubmissionError::Guarded(run)),
            _ => {
                let detail = format!("session took no key: {run:?}");
                Err(before_payload(logical, &detail, None))
            }
        }
    }
}

impl CodexSeat for CoreExecution {
    fn type_in(
        &self,
        (logical, channel, nonce): (&str, u64, &str),
        plan: &[TuiInputAction],
        first: bool,
        cancel: Option<&CancelToken>,
    ) -> PlanRun {
        let prompt = plan_text(plan);
        let run = if first {
            let recorded = || hook_logged(channel, logical, nonce).unwrap_or(true);
            first_prompt(self, cancel, &recorded, &prompt).unwrap_or_else(|why| {
                tracing::warn!(logical, why, "the first input was not delivered");
                InputRun::Refused(InputRefusal::Unknown)
            })
        } else {
            typed(self.submit(&prompt))
        };
        if matches!(run, InputRun::Refused(_) | InputRun::Cancelled { .. }) {
            return PlanRun::untouched(run);
        }
        PlanRun {
            run,
            composer_mutated: true,
            enter_attempted: true,
        }
    }
}

/// Types the first prompt of the session this turn started. `Err` says why it was not delivered;
/// a session that may have swallowed it is closed first, so the prompt can go to another.
fn first_prompt(
    core: &CoreExecution,
    cancel: Option<&CancelToken>,
    recorded: &dyn Fn() -> bool,
    prompt: &str,
) -> Result<InputRun, String> {
    let input = FirstInput {
        host: core.host(),
        session: core.session(),
        cancelled: &|| cancel_requested(cancel),
        recorded,
    };
    let why = match input.submit(|| core.submit(prompt)) {
        FirstSubmitOutcome::Started => return Ok(InputRun::Applied),
        FirstSubmitOutcome::NotSent(_) if cancel_requested(cancel) => {
            return Ok(InputRun::Cancelled { confirmed: 0 });
        }
        FirstSubmitOutcome::NotSent(why) => return Err(format!("{why:?}")),
        FirstSubmitOutcome::UnconfirmedNotDelivered(why) => why,
    };
    match core.close() {
        Ok(()) if recorded() => Ok(InputRun::Applied),
        Ok(()) => Err(why),
        Err(kept) => Ok(unclear(format!("{why}; its session still runs: {kept:?}"))),
    }
}

/// What one send left in the session.
fn typed(sent: Result<SubmitAck, HostError>) -> InputRun {
    match sent.map(|ack| ack.mutation) {
        Ok(HostMutation::Confirmed) => InputRun::Applied,
        Ok(HostMutation::Indeterminate(why)) => unclear(why),
        refused => {
            tracing::warn!(?refused, "session input refused");
            InputRun::Refused(InputRefusal::Unknown)
        }
    }
}

/// A send nobody can judge counts as one that may have been submitted.
fn unclear(why: String) -> InputRun {
    InputRun::Indeterminate {
        confirmed: 1,
        cause: StopCause::Send(why),
    }
}

/// The input stays queued for another session; the channel is told once if that one fails too.
fn undelivered(logical: &str, detail: String) -> SubmissionError {
    first_key_held(&detail);
    SubmissionError::Held(PreparationHold {
        target: logical.into(),
        reason: PreparationHold::COLD_PANE_UNOBSERVED,
        phase: EffectPhase::BeforePayload,
        detail,
        modal: false,
        unproven: None,
    })
}

/// Whether the transcript shows a prompt after byte `before`; an unreadable one counts as if.
fn prompt_recorded(transcript: &Path, before: u64) -> bool {
    let read = std::fs::File::open(transcript).and_then(|mut file| {
        let mut added = Vec::new();
        file.seek(SeekFrom::Start(before))?;
        file.read_to_end(&mut added).map(|_| added)
    });
    match read {
        Ok(added) => String::from_utf8_lossy(&added).lines().any(is_turn_prompt),
        Err(error) => error.kind() != ErrorKind::NotFound,
    }
}

#[cfg(test)]
#[path = "hosted_turn_launch_tests.rs"]
mod tests;
