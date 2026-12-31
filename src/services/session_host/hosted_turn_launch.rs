use std::cell::RefCell;
use std::path::Path;
use std::sync::mpsc::Sender;

use sqlx::PgPool;
use tokio::runtime::Handle;

use super::event_stream::{FirstInput, FirstSubmitOutcome};
use super::hosted_run::{HostedRun, taken, typed, unclear};
use super::registry::{self, CoreExecution, core_host, end_session, live_process};
use super::terminal_choice::{Mode, note_live, switch_mode};
use super::thread_host::{hosted_parent, switch_resume, switching_to};
use super::traits::InteractiveSessionHost;
use super::{
    CreateError, CreateSpec, HostError, HostKey, HostKind, HostLiveness, HostMutation,
    HostSessionRef, Osc7501State, SubmitAck,
};
use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
use crate::db::dispatched_sessions::hosted_execution::{
    ExpectedExecution, HostedCasOutcome, HostedExecution, HostedLaunch, HostedLocation,
    HostedLookup, HostedObservation, HostedOwner, HostedRecord, HostedState, ProcessStamp,
    record_launch_evidence_pg,
};
use crate::domain::host_observation::EffortResume;
use crate::domain::provider::ProviderKind;
use crate::domain::retry_wait::RetryCause;
use crate::services::agent_protocol::StreamMessage;
use crate::services::agy_acp::relay::launch::CreateView;
use crate::services::claude::hosted_turn::first_input::{
    Written, before_payload, ready_write, run_input, watch_retry,
};
use crate::services::claude::hosted_turn::{
    Attached, HostedTurn, HostedTurnPorts, Seat, attach, bound_source, dispatch, handoff, load,
    not_held, prompt_recorded, retry_probe, start_logged,
};
use crate::services::claude_tui::composer_lock::with_composer_mutation_lock;
use crate::services::claude_tui::guarded_outcome::SubmissionError;
use crate::services::claude_tui::host_input::{
    EMPTY_COMPOSER_KEYS, HostedPane, InputRefusal, InputRun, PlanRun, StopCause, past_completion,
};
use crate::services::claude_tui::input::{EffectPhase, PreparationHold};
use crate::services::claude_tui::owner_input::{Lineage, first_key_held};
use crate::services::codex::hosted_turn::{
    self as codex_turn, CodexHostedPorts, CodexHostedTurn, CodexSeat, hook_logged, prompt_logged,
    verified_start,
};
use crate::services::codex_tui::input::{TuiInputAction, submission::plan_text};
use crate::services::codex_tui::signal::CodexPane;
use crate::services::hosted_launch::RecordedRelay;
use crate::services::hosted_launch::{
    ChildLaunchPlan, HostedLaunchEndpoint, HostedLaunchError, HostedLaunchOutcome,
    HostedLaunchRequest, Prepare, Reserved, ResumePreparation, Start, relay_inactive, relay_spec,
    reserve_alone, retire::Scope, retire_own_pending, retire_unsent, unplaced::launch_in_flight,
};
use crate::services::platform::merged_runtime_path;
use crate::services::provider::{CancelToken, cancel_requested};
use crate::services::runtime_store::channel_prefs::settle_move;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_prompt_dedupe::binding_context::execution_context;

pub fn claude(
    turn: HostedTurn<'_>,
    kind: HostKind,
    child: Option<ChildLaunchPlan>,
    ports: &dyn HostedTurnPorts,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    let (owner, endpoint) = (turn.owner.clone(), turn.endpoint.clone());
    let place = Place::new(turn.pool, (turn.channel_id, &owner), (kind, &endpoint))?;
    let source = |turn: &HostedTurn<'_>, runtime: &Handle, child: Option<ChildLaunchPlan>| {
        let launch = |turn: &HostedTurn<'_>, child, lineage| {
            let (child, start) = (
                turn.launch_child(child)?,
                place.starter(turn.model, turn.effort)?,
            );
            let attached = handoff::launch_on(turn, runtime, ports, child, &*start)?;
            Ok((attached, lineage))
        };
        let Some(record) = place.running(turn.row)? else {
            return launch(turn, child, Lineage::Created);
        };
        let after = |lineage| {
            let row = place.row(record)?;
            let child = turn.plan_child(Some(&row), row.session_key())?;
            let turn = HostedTurn {
                row: Some(&row.record),
                ..turn.clone()
            };
            launch(&turn, child, lineage)
        };
        if record.state == HostedState::Bound {
            if !place.retired_for_settings(turn, record)? {
                return Ok((bound_source(turn, ports, record)?, Lineage::Existing));
            }
            let previous_nonce = record.execution_nonce.clone();
            return after(Lineage::Replaced { previous_nonce });
        }
        if place.earlier(record)?.is_none() {
            return after(Lineage::Created);
        }
        let nonce = record.execution_nonce.clone();
        let context = execution_context("claude", &nonce)?;
        let resumed = context.launch_mode == "resume";
        let session = context
            .expected_native_session_id
            .ok_or("the pending launch named no session")?;
        if !start_logged(turn.channel_id, &owner.logical_key, &nonce, &session) {
            let detail = format!("session {session} runs but logged no start yet");
            let cause = RetryCause::PendingUnstarted { nonce };
            let at = (turn.pool, &owner, turn.channel_id);
            return Err(retry_probe::refused(at, Some(&session), cause, &detail));
        }
        let attached = attach(turn, runtime, ports, &nonce, (&session, resumed))?;
        Ok((attached, Lineage::PendingAttached { nonce }))
    };
    let settle = |_| place.settle(false);
    dispatch::execute_on::<CoreExecution>(turn, child, ports, sender, settle, source)
}

pub fn codex(
    turn: CodexHostedTurn<'_>,
    kind: HostKind,
    child: Option<ChildLaunchPlan>,
    ports: &dyn CodexHostedPorts,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    let (owner, endpoint) = (turn.owner.clone(), turn.endpoint.clone());
    let place = Place::new(turn.pool, (turn.channel_id, &owner), (kind, &endpoint))?;
    place.running(turn.row)?;
    let pending =
        |turn: &CodexHostedTurn<'_>, record: &HostedExecution, _: codex_turn::Kept<'_>| {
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
            match core.reported() {
                Some(Osc7501State::Working) => {
                    return Err(format!("codex execution {nonce} works but sent no hook"));
                }
                Some(Osc7501State::Blocked) => {
                    let detail = format!("codex execution {nonce} waits for an answer");
                    let nonce = nonce.clone();
                    let cause = RetryCause::PendingUnstarted { nonce };
                    let at = (turn.pool, &owner, turn.channel_id);
                    return Err(retry_probe::refused(at, None, cause, &detail));
                }
                _ => {}
            }
            core.close().map_err(|why| format!("{nonce}: {why:?}"))?;
            place.retire(record)?;
            Ok(false)
        };
    let launcher = || place.starter(None, None);
    let opening = turn.prompt.is_empty();
    codex_turn::execute_on::<CoreExecution>(
        turn,
        child,
        ports,
        sender,
        (&launcher, &pending),
        |ran| place.settle(opening && ran),
        registry::registered(kind).map_or(&[], |host| host.codex_args),
    )
}

#[derive(Clone)]
pub struct Place<'a> {
    relay: RecordedRelay,
    gateway: Option<(&'a OwnershipGate, u64)>,
    pool: &'a PgPool,
    channel: u64,
    owner: &'a HostedOwner,
    kind: HostKind,
    endpoint: &'a HostedLaunchEndpoint,
    runtime: Handle,
}

enum Made {
    Runs(String, ProcessStamp),
    Nothing(String),
    Unknown(String),
}

impl<'a> Place<'a> {
    fn new(
        pool: &'a PgPool,
        (channel, owner): (u64, &'a HostedOwner),
        (kind, endpoint): (HostKind, &'a HostedLaunchEndpoint),
    ) -> Result<Self, String> {
        Ok(Self {
            relay: None,
            gateway: None,
            pool,
            channel,
            owner,
            kind,
            endpoint,
            runtime: Handle::try_current().map_err(|error| error.to_string())?,
        })
    }

    pub fn recorded(
        pool: &'a PgPool,
        at: (u64, &'a HostedOwner),
        endpoint: (HostKind, &'a HostedLaunchEndpoint),
        relay: RecordedRelay,
        gate: (&'a OwnershipGate, u64),
    ) -> Result<Self, String> {
        let mut place = Self::new(pool, at, endpoint)?;
        place.relay = relay;
        place.gateway = Some(gate);
        Ok(place)
    }

    fn admitted<T>(&self, effect: impl FnOnce() -> T) -> Result<T, String> {
        let Some((gate, epoch)) = self.gateway else {
            return Ok(effect());
        };
        gate.admit(|now| (now == epoch).then(effect))
            .flatten()
            .ok_or_else(|| "agy gateway changed".into())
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
            named_session: self.endpoint.session_name.clone(),
            pane_id: handle,
        }
    }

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
        self.validate_target(record)?;
        Ok(Some(record))
    }

    fn validate_target(&self, record: &HostedExecution) -> Result<(), String> {
        let (host, ep) = (self.kind.as_str(), self.endpoint);
        let here =
            |launch: &HostedLaunch| launch.on_endpoint(host, &ep.config_key, &ep.socket_addr);
        match (&record.location, &record.launch) {
            (Some(at), _) if !self.holds(record) => Err(format!(
                "the channel's session still runs on {}; /terminal moves it",
                at.host
            )),
            (None, launch) if !launch.as_ref().is_some_and(here) => Err(format!(
                "only {} can tell what the last launch left",
                record.persisted_host()
            )),
            _ => Ok(()),
        }
    }

    fn holds(&self, record: &HostedExecution) -> bool {
        let at = record.location.as_ref();
        at.is_some_and(|at| *at == self.location(at.pane_id.clone()))
    }

    pub fn starter(
        &self,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Box<Start<'a>>, String> {
        let (place, host) = (self.clone(), self.host()?);
        let core = HostedLaunch {
            host: self.kind.as_str().to_owned(),
            endpoint_config_key: self.endpoint.config_key.clone(),
            socket_addr: self.endpoint.socket_addr.clone(),
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
        };
        Ok(Box::new(move |launch, prepare, resume| {
            place.create((host.as_ref(), core.clone()), launch, prepare, resume)
        }))
    }

    fn retired_for_settings(
        &self,
        turn: &HostedTurn<'_>,
        record: &HostedExecution,
    ) -> Result<bool, String> {
        let nonce = &record.execution_nonce;
        let same = |kept: &HostedLaunch| {
            kept.model.as_deref() == turn.model
                && kept.starts_ultra() == (turn.effort == Some("ultra"))
        };
        if record.launch.as_ref().is_none_or(same) {
            return Ok(false);
        }
        with_composer_mutation_lock(&self.owner.logical_key, || {
            let core = <CoreExecution as Seat>::of(record)?;
            if cancel_requested(turn.cancel.as_deref())
                || super::hosted_run::ready_pane(&core, &self.owner.logical_key).is_err()
            {
                return Ok(false);
            }
            not_held(nonce)?;
            self.row(record)?;
            if cancel_requested(turn.cancel.as_deref())
                || super::hosted_run::ready_pane(&core, &self.owner.logical_key).is_err()
            {
                return Ok(false);
            }
            core.close().map_err(|why| format!("{nonce}: {why:?}"))?;
            self.retire(record).map(|()| true)
        })
    }

    fn create(
        &self,
        (host, core): (&dyn InteractiveSessionHost, HostedLaunch),
        launch: HostedLaunchRequest,
        prepare: Prepare<'_>,
        resume: Option<ResumePreparation>,
    ) -> Result<HostedLaunchOutcome, HostedLaunchError> {
        let parent =
            hosted_parent(self.channel).map_err(|why| HostedLaunchError::NotSent(why.into()))?;
        let labels = [
            ("adk_provider", Some(self.owner.provider.clone())),
            ("adk_channel", Some(self.owner.channel_id.clone())),
            ("adk_logical", Some(self.owner.logical_key.clone())),
            ("adk_parent", parent.map(|parent| parent.to_string())),
        ];
        let labels: Vec<_> = (labels.into_iter())
            .filter_map(|(name, value)| Some((name, value?)))
            .collect();
        let reserved = reserve_alone(self.pool, launch, prepare, resume, Some(core), &self.relay);
        let reserved = self.runtime.block_on(reserved)?;
        let nonce = reserved.in_flight.nonce().to_owned();
        let program = format!("exec {}", reserved.command.command);
        let path = merged_runtime_path().map(|path| ("PATH".to_owned(), path));
        let title = crate::services::channel_roles::config_projection::channel_name(self.channel);
        let spec = CreateSpec {
            host_name: title.as_deref().unwrap_or(&self.owner.logical_key),
            cwd: &reserved.command.cwd,
            argv: &["/bin/sh".into(), "-c".into(), program],
            env: &path.into_iter().collect::<Vec<_>>(),
            idempotency_key: &nonce,
            labels: &labels,
        };
        let proceed = self.runtime.block_on(async {
            use super::{hosted::external_probe::available, thread_host::registration};
            use crate::db::dispatched_sessions::hosted_execution::external::detached;
            !detached(self.pool, &self.owner.channel_id)
                .await
                .unwrap_or(true)
                && (registration(self.channel).is_none()
                    || available(self.channel, &self.owner.provider).await)
        });
        let create = || {
            if let Some(relay) = &self.relay {
                let witness = host.server_witness().map_err(|e| format!("{e:?}"))?;
                relay.admit(CreateView {
                    endpoint: self.endpoint,
                    label: &self.owner.logical_key,
                    nonce: &nonce,
                    cwd: spec.cwd,
                    command: &reserved.command.command,
                    witness: &witness,
                })?;
            }
            self.admitted(|| make(host, &spec))
        };
        let made = match reserved.checked.begin_effect() {
            Ok(_permit) if proceed => create().unwrap_or_else(Made::Nothing),
            Ok(_) => Made::Nothing("the registered conversation is unavailable".into()),
            Err(why) => Made::Nothing(why),
        };
        let unclear = |detail: String| {
            Ok(HostedLaunchOutcome::Indeterminate {
                execution_nonce: nonce.clone(),
                detail,
            })
        };
        let (handle, process) = match made {
            Made::Runs(handle, process) => (handle, process),
            Made::Nothing(why) => {
                let owner = (self.owner, SessionIdentityKind::DiscordChannel);
                let error = HostedLaunchError::NotSent(why);
                let retired = retire_unsent(self.pool, owner, &nonce, error);
                return Err(self.runtime.block_on(retired));
            }
            Made::Unknown(why) => return unclear(why),
        };
        #[cfg(any(test, feature = "test-support"))]
        crate::services::hosted_launch::clear_epoch::test_support::before_projection(self.owner);
        let HostedLookup::Found(row) = self.runtime.block_on(load(self.pool, self.owner)) else {
            return unclear(format!("session {handle}: its row is unreadable"));
        };
        let mode =
            Mode::running(matches!(&row.record, HostedRecord::Known(now) if now.is_recorded()));
        note_live(self.channel, Some((self.kind, mode)));
        match self.record_evidence(&row, &nonce, (handle, process)) {
            Ok(location) => Ok(HostedLaunchOutcome::Launched {
                execution_nonce: nonce,
                location,
            }),
            Err(why) => unclear(why),
        }
    }

    fn record_evidence(
        &self,
        row: &HostedObservation,
        nonce: &str,
        (handle, process): (String, ProcessStamp),
    ) -> Result<HostedLocation, String> {
        let location = self.location(handle);
        let expected = ExpectedExecution::created(self.owner, nonce, process);
        let at = location.clone();
        let recorded = record_launch_evidence_pg(self.pool, row, self.owner, nonce, at, expected);
        match self.runtime.block_on(recorded) {
            Ok(HostedCasOutcome::Written) => Ok(location),
            other => Err(format!(
                "session {} not recorded: {other:?}",
                location.pane_id
            )),
        }
    }

    pub fn settle_pending(
        &self,
        record: &HostedExecution,
        quiet: Result<(), String>,
    ) -> Result<HostedState, String> {
        self.validate_target(record)?;
        if record.is_recorded() && !relay_inactive(record).map_err(|error| error.to_string())? {
            return self.verify_resident(record).map(|()| HostedState::Pending);
        }
        quiet?;
        match self.earlier(record)? {
            None => Ok(HostedState::Retired),
            Some(core) if !record.is_recorded() => {
                core.close().map_err(|why| format!("{why:?}"))?;
                self.retire(record).map(|()| HostedState::Retired)
            }
            Some(_) => Err("the recorded execution still holds its channel".into()),
        }
    }

    fn verify_resident(&self, record: &HostedExecution) -> Result<(), String> {
        let nonce = &record.execution_nonce;
        let held = |why: &str| format!("recorded launch {nonce} still holds its channel: {why}");
        if launch_in_flight(nonce) {
            return Err(held("it is still being created"));
        }
        let host = self.host()?;
        let server = || host.server_witness().map_err(|e| format!("{e:?}"));
        let witness = server()?;
        let handle = host
            .find_by_idempotency_key(nonce)
            .map_err(|error| held(&format!("{error:?}")))?
            .ok_or_else(|| held("no session carries its key"))?
            .handle;
        let session = HostSessionRef {
            kind: self.kind,
            name: &handle,
        };
        let process = live_process(&*host, session)
            .map_err(|error| held(&format!("{error:?}")))?
            .ok_or_else(|| held("its program ended"))?;
        let placed = record.location.as_ref();
        let expected = record.expected.as_ref();
        if placed.is_some_and(|at| at.pane_id != handle)
            || expected.is_some_and(|expected| expected.root != process)
            || !relay_spec(record).is_some_and(|spec| spec.recorded())
            || server()? != witness
        {
            return Err(held("its evidence differs"));
        }
        let row = self.row(record)?;
        if placed.is_none() {
            self.record_evidence(&row, nonce, (handle, process))?;
        }
        Ok(())
    }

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
        let host = self.host()?;
        let found = host.find_by_idempotency_key(nonce);
        if let Some(found) = found.map_err(|error| format!("launch {nonce}: {error:?}"))? {
            let session = HostSessionRef {
                kind: self.kind,
                name: &found.handle,
            };
            self.admitted(|| {
                end_session(&*host, session, nonce, false, &|| host.liveness(session))
            })?
            .map_err(|why| format!("launch {nonce}: {why:?}"))?;
        }
        let retired = retire_own_pending(self.pool, self.owner, nonce, None);
        match self.runtime.block_on(retired)? {
            HostedCasOutcome::Written => Ok(()),
            HostedCasOutcome::Stale => Err(format!("launch {nonce} changed as it was retired")),
        }
    }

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

    fn settle(&self, opened: bool) {
        let read = self.runtime.block_on(load(self.pool, self.owner));
        let HostedLookup::Found(row) = read else {
            return;
        };
        let HostedRecord::Known(record) = &row.record else {
            return;
        };
        if opened && let Some(core) = CoreExecution::of(record) {
            let first = FirstInput {
                host: core.host(),
                session: core.session(),
                cancelled: &|| false,
                recorded: &|| Ok(false),
            };
            if !first.opened() {
                tracing::warn!(channel = self.channel, "the opened session ended");
            }
        }
        let mut state = record.state;
        if state != HostedState::Retired
            && registry::recorded_liveness(record) == super::HostLiveness::DeadOrAbsent
        {
            let retired = registry::retire(self.pool, &row, Scope::Ended);
            match self.runtime.block_on(retired) {
                Ok(_) => state = HostedState::Retired,
                Err(why) => tracing::warn!(channel = self.channel, ?why, "ended session kept"),
            }
        }
        if switching_to(self.channel, Mode::Tui) != Some(self.kind) {
            return;
        }
        let committed = match state {
            HostedState::Retired if super::thread_host::registration(self.channel).is_some() => {
                return;
            }
            HostedState::Retired => false,
            HostedState::Bound if self.holds(record) && self.arrived(record) => true,
            HostedState::Pending if opened && self.holds(record) && self.arrived(record) => true,
            HostedState::Bound | HostedState::Pending => return,
        };
        let arrived = committed.then_some(self.kind.as_str());
        let settled = settle_move(self.pool, self.channel, arrived);
        if let Err(error) = self.runtime.block_on(settled) {
            tracing::warn!(channel = self.channel, error, "terminal choice not saved");
        }
    }

    fn arrived(&self, record: &HostedExecution) -> bool {
        if let Some(mode) = switch_mode(self.channel) {
            return mode == Mode::running(record.is_recorded());
        }
        switch_resume(self.channel).is_none_or(|moved| {
            execution_context(&self.owner.provider, &record.execution_nonce)
                .is_ok_and(|now| now.expected_native_session_id == Some(moved.native_session))
        })
    }
}

fn make(host: &dyn InteractiveSessionHost, spec: &CreateSpec<'_>) -> Made {
    let session = match host.create(spec) {
        Ok(session) => session,
        Err(CreateError::Indeterminate(why)) => {
            match host.find_by_idempotency_key(spec.idempotency_key) {
                Ok(Some(session)) => session,
                other => return Made::Unknown(format!("{why}; looked for it again: {other:?}")),
            }
        }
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

    fn working(&self) -> bool {
        self.reported() == Some(Osc7501State::Working)
    }

    fn moved(channel: u64) -> Option<EffortResume> {
        switch_resume(channel)
    }

    fn write(
        (logical, cancel): (&str, Option<&CancelToken>),
        (attached, first): (Attached<Self>, bool),
        prompt: &str,
        sender: &Sender<StreamMessage>,
    ) -> Written<Self> {
        let lost = RefCell::new(None);
        let ran = run_input(
            (logical, cancel),
            attached,
            sender,
            |attached, before, _| {
                let core = &attached.target;
                if !first {
                    let run = ready_write(logical, attached, cancel, |followup| {
                        typed(core.submit_checked(prompt, followup))
                    });
                    let _ = crate::services::claude::hosted_turn::composer::take_touched();
                    return run;
                }
                let recorded = || {
                    prompt_recorded(&attached.transcript, before).map_err(|error| error.to_string())
                };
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
                if !first {
                    let kind = submitted.attached.target.session().kind;
                    watch_retry(logical, submitted.attached);
                    check_dialog(kind, logical, &run)?;
                }
                let detail = format!("session took no key: {run:?}");
                let unproven = match run {
                    InputRun::Refused(InputRefusal::Unproven(end)) => Some(end),
                    _ => None,
                };
                Err(before_payload(logical, &detail, unproven))
            }
        }
    }
}

fn check_dialog(kind: HostKind, logical: &str, run: &InputRun) -> Result<(), SubmissionError> {
    use crate::services::claude_tui::{input::PreparationHold, readiness::WaitCause};
    if kind == HostKind::HerdrCore
        && matches!(
            run,
            InputRun::Refused(InputRefusal::Waits(WaitCause::Dialog))
        )
    {
        first_key_held(PreparationHold::MODAL);
        return Err(SubmissionError::Held(PreparationHold::before(
            logical,
            PreparationHold::MODAL,
            "waiting for a choice".into(),
        )));
    }
    Ok(())
}

impl CodexSeat for CoreExecution {
    fn switches(&self) -> bool {
        true
    }

    fn switch(&self, command: &str) -> bool {
        matches!(typed(self.submit(command)), InputRun::Applied)
    }

    fn type_in(
        &self,
        (logical, channel, nonce): (&str, u64, &str),
        plan: &[TuiInputAction],
        first: bool,
        cancel: Option<&CancelToken>,
    ) -> Result<PlanRun, SubmissionError> {
        let text = plan_text(plan);
        let prompt = past_completion(&text);
        let run = if first {
            let recorded = || prompt_logged(channel, logical, nonce);
            first_prompt(self, cancel, &recorded, &prompt)
                .map_err(|why| undelivered(logical, why))?
        } else {
            typed(self.submit(&prompt))
        };
        check_dialog(self.session().kind, logical, &run)?;
        if matches!(run, InputRun::Refused(_) | InputRun::Cancelled { .. }) {
            return Ok(PlanRun::untouched(run));
        }
        Ok(PlanRun {
            run,
            composer_mutated: true,
            enter_attempted: true,
        })
    }
}

fn first_prompt(
    core: &CoreExecution,
    cancel: Option<&CancelToken>,
    recorded: &dyn Fn() -> Result<bool, String>,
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
        FirstSubmitOutcome::Indeterminate(why) => return Ok(unclear(why)),
        FirstSubmitOutcome::UnconfirmedNotDelivered(why) => why,
    };
    match core.close() {
        Ok(()) => match recorded() {
            Ok(true) => Ok(InputRun::Applied),
            Ok(false) => Err(why),
            Err(unread) => Ok(unclear(format!("{why}; its record is unread: {unread}"))),
        },
        Err(kept) => Ok(unclear(format!("{why}; its session still runs: {kept:?}"))),
    }
}

fn undelivered(logical: &str, detail: String) -> SubmissionError {
    first_key_held(&detail);
    SubmissionError::Held(PreparationHold {
        target: logical.into(),
        reason: PreparationHold::COLD_PANE_UNOBSERVED,
        phase: EffectPhase::BeforePayload,
        detail,
        unproven: None,
    })
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests;
