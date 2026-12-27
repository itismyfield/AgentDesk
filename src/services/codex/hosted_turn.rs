#[cfg(unix)]
pub mod busy;
mod first_input;
use crate::services::codex_tui::busy_inject::{NativeEnd, latest_snapshot};
mod replacement;
pub use replacement::ChangedOptions;
use replacement::TurnSettings;
#[cfg(unix)]
pub mod restart_intent;
use restart_intent::{Previous, StartIntent};

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use crate::services::session_host::thread_host::hosted_parent;
use sqlx::PgPool;
use tokio::runtime::Handle;

use super::CodexLaunchOptions;
use super::tui_session_launch::{
    CodexHostedLaunchable, codex_hosted_home, codex_hosted_launch_admissible,
    prepare_codex_hosted_launch,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLookup, HostedOwner, HostedRecord, HostedState, resume_plan,
};
use crate::domain::host_observation::EffortResume;
use crate::services::agent_protocol::{RuntimeHandoff, RuntimeHandoffKind, StreamMessage};
use crate::services::claude::hosted_turn::{
    Confirmed, HoldRelease, Seat, launched, load, not_held, release_hold,
};
use crate::services::claude_tui::guarded_outcome::SubmissionError;
use crate::services::claude_tui::owner_input::Lineage;
use crate::services::codex_tui::busy_inject::Veto;
use crate::services::codex_tui::host_input::{InputRun, LEGACY_INPUT, PlanRun};
use crate::services::codex_tui::input::{
    PROMPT_READY_CANCELLED_ERROR, TuiInputAction, plan_prompt_submit, with_composer_mutation_lock,
};
use crate::services::codex_tui::signal::CodexPane;
use crate::services::codex_tui::warm_followup::evidence;
use crate::services::discord::session_transition::UnplacedLease;
use crate::services::hosted_launch::{
    ChildLaunchPlan, HostedLaunchCommand, HostedLaunchEndpoint, HostedLaunchRequest, Launcher,
    OwnerPort, ResumePreparation, check_child, clear_epoch,
};
use crate::services::provider::cancel_token_claude_interrupt::{
    HostedTurnStart, hosted_stop_settlement_available,
};
use crate::services::provider::{
    CancelToken, ProviderKind, ReadOutputResult, cancel_requested, is_readonly_tool_policy,
};
use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
use crate::services::tui_prompt_dedupe::binding_events::{
    BindingCause, BindingTarget, SourceId, binding_events_since, subscribe_binding_events,
};

const SOURCE_WAIT: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct CodexHostedTurn<'a> {
    pub pool: &'a PgPool,
    pub owner: HostedOwner,
    pub channel_id: u64,
    pub endpoint: HostedLaunchEndpoint,
    pub row: Option<&'a HostedRecord>,
    pub session_id: Option<&'a str>,
    pub prompt: &'a str,
    pub working_dir: &'a str,
    pub system_prompt: Option<&'a str>,
    pub allowed_tools: &'a [String],
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub fast_mode: Option<bool>,
    pub compact_token_limit: Option<u64>,
    pub cancel: Option<Arc<CancelToken>>,
    pub bootstrap: bool,
}

pub trait CodexHostedPorts {
    fn attach(
        &self,
        owner: &HostedOwner,
        record: &HostedExecution,
        source: &SourceId,
        confirmed: Confirmed<'_>,
    ) -> Result<bool, String>;
    fn confirm_bound(
        &self,
        owner: &HostedOwner,
        record: &HostedExecution,
        confirmed: Confirmed<'_>,
    ) -> Result<(), String>;
    fn unplaced_lease(&self, _owner: &HostedOwner) -> Result<UnplacedLease, String> {
        Err("no channel lease".into())
    }
    fn owner_port(&self) -> OwnerPort;
    fn save_settings_resume(&self, _: &HostedExecution, _: String) -> Result<String, String> {
        Err("no Codex restart owner".into())
    }
    fn cancel_settings_resume(&self, _: String) -> Result<(), String> {
        Err("no Codex restart owner".into())
    }
    fn effort_resume(&self) -> Result<Option<EffortResume>, String> {
        Ok(None)
    }
}

pub(crate) trait CodexSeat: Seat + CodexPane {
    fn switches(&self) -> bool {
        false
    }
    fn switch(&self, _command: &str) -> bool {
        false
    }
    fn type_in(
        &self,
        at: (&str, u64, &str),
        plan: &[TuiInputAction],
        first: bool,
        cancel: Option<&CancelToken>,
    ) -> PlanRun;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PromptRefused {
    NoSource,
    LaunchOptionsChanged,
}

fn refused(why: PromptRefused) -> String {
    format!("hosted turn: codex prompt refused: {why:?}")
}

fn runtime() -> Result<Handle, String> {
    Handle::try_current().map_err(|error| format!("hosted turn: {error}"))
}

pub(crate) type Kept<'a> = &'a dyn Fn() -> Result<(), String>;
pub(crate) type LookPending<'a> =
    &'a dyn Fn(&CodexHostedTurn<'_>, &HostedExecution, Kept<'_>) -> Result<bool, String>;

pub(crate) fn execute_on<T: CodexSeat>(
    turn: CodexHostedTurn<'_>,
    child: Option<ChildLaunchPlan>,
    ports: &dyn CodexHostedPorts,
    sender: Sender<StreamMessage>,
    launcher: Launcher<'_>,
    pending: LookPending<'_>,
    still_screen: bool,
) -> Result<(), String> {
    check_child(
        child.as_ref(),
        &turn.owner,
        &turn.endpoint,
        turn.row,
        "child predecessor changed",
    )?;
    let runtime = runtime()?;
    let _launching = clear_epoch::Launching::enter(&turn.owner)?;
    #[cfg(unix)]
    let attempt = crate::services::codex_tui::execution_end::attempt::begin(
        Some(turn.channel_id),
        Some(&turn.owner.logical_key),
    );
    crate::services::provider::hosted_before_start::prepare_interrupt(
        ProviderKind::Codex,
        &turn.owner,
        turn.cancel.as_deref(),
        PROMPT_READY_CANCELLED_ERROR,
    )?;
    crate::services::provider::hosted_before_start::observed_execution(
        turn.cancel.as_deref(),
        || {
            let mut settings = TurnSettings::new(&turn);
            settings.options.still_screen = still_screen;
            let (nonce, lineage) = match turn.row {
                Some(HostedRecord::Known(record)) if record.state == HostedState::Bound => {
                    let target: T = Seat::of(record)?;
                    ports.confirm_bound(&turn.owner, record, &|| target.confirmed())?;
                    let plan = plan_prompt_submit(turn.prompt)?;
                    let previous = match settings.replacement(record)? {
                        Some(old) if settings.switched(&turn, ports, &target, &old)? => None,
                        previous => previous,
                    };
                    let Some(previous) = previous else {
                        drop(settings);
                        attempt.finish_spawn();
                        return followup(&turn, Arc::new(target), record, plan, sender);
                    };
                    let started = (settings, Some(previous), None);
                    let nonce = fresh_launch::<T>(&turn, &runtime, ports, started, launcher)?;
                    let previous_nonce = record.execution_nonce.clone();
                    (nonce, Lineage::Replaced { previous_nonce })
                }
                Some(HostedRecord::Known(record)) if record.state == HostedState::Pending => {
                    let kept = || settings.kept(&record.execution_nonce);
                    if pending(&turn, record, &kept)? {
                        (record.execution_nonce.clone(), Lineage::Pending)
                    } else {
                        let started = (settings, None, None);
                        let nonce = fresh_launch::<T>(&turn, &runtime, ports, started, launcher)?;
                        (nonce, Lineage::Created)
                    }
                }
                Some(HostedRecord::Unknown(_)) => {
                    return Err("hosted turn: unreadable hosted record".into());
                }
                _ => {
                    let started = (settings, None, child);
                    let nonce = fresh_launch::<T>(&turn, &runtime, ports, started, launcher)?;
                    (nonce, Lineage::Created)
                }
            };
            #[cfg(unix)]
            attempt.finish_spawn();
            first_prompt::<T>(&turn, &runtime, ports, &nonce, lineage, sender)
        },
    )
}
pub fn launch_options(turn: &CodexHostedTurn<'_>) -> CodexLaunchOptions {
    let tools = Some(turn.allowed_tools);
    let instructions = super::compose_codex_developer_instructions(turn.system_prompt, tools);
    CodexLaunchOptions::new("")
        .with_developer_instructions(instructions.as_deref())
        .with_readonly_mode(is_readonly_tool_policy(tools))
        .with_tui_settings(
            turn.model,
            turn.effort,
            turn.compact_token_limit,
            turn.fast_mode,
            turn.working_dir,
        )
}

fn provider_home(logical: &str) -> Option<PathBuf> {
    let profile = crate::services::discord::org_schema::overlay_from_tmux_session(
        ProviderKind::Codex,
        logical,
    );
    codex_hosted_home(&profile.ok()?)
}

fn launch_of(
    turn: &CodexHostedTurn<'_>,
    provider_root: Option<PathBuf>,
    start: StartIntent,
) -> (HostedLaunchRequest, Option<Previous>) {
    let (resume, previous) = match start {
        StartIntent::Fresh => (None, None),
        StartIntent::Resume(id, start) => (Some((id, start)), None),
        StartIntent::Fallback(previous) => (None, Some(previous)),
    };
    let (native, resume_start) = resume.unzip();
    let launch = HostedLaunchRequest {
        child: None,
        endpoint: Some(turn.endpoint.clone()),
        owner: turn.owner.clone(),
        channel_id: Some(turn.channel_id),
        expected_native_session_id: native,
        resume: resume_start.is_some(),
        provider_root,
        resume_start,
    };
    (launch, previous)
}

fn fresh_launch<T: CodexSeat>(
    turn: &CodexHostedTurn<'_>,
    runtime: &Handle,
    ports: &dyn CodexHostedPorts,
    (settings, previous, child): (
        TurnSettings<'_>,
        Option<replacement::Replacement<'_>>,
        Option<ChildLaunchPlan>,
    ),
    launcher: Launcher<'_>,
) -> Result<String, String> {
    let needs_child = hosted_parent(turn.channel_id)?.is_some() && child.is_none();
    if needs_child
        && previous.is_none()
        && !matches!(turn.row, Some(HostedRecord::Known(record)) if record.state == HostedState::Pending)
    {
        return Err("child launch requires parent authority".into());
    }
    let launchable = codex_hosted_launch_admissible()
        .map_err(|refused| format!("codex hosted launch refused: {refused:?}"))?;
    let open = launcher()?;
    let logical = &turn.owner.logical_key;
    let overlay = crate::services::discord::org_schema::overlay_from_tmux_session(
        ProviderKind::Codex,
        logical,
    )?;
    let home = codex_hosted_home(&overlay).ok_or("codex hosted launch: no Codex home")?;
    let replacing = previous.is_some();
    let _lease = previous
        .map(|previous| replacement::retire::<T>(turn, runtime, ports, previous, &home))
        .transpose()?;
    let mut retired = None;
    if let Some(HostedRecord::Known(old)) = turn.row {
        let HostedLookup::Found(row) = runtime.block_on(load(turn.pool, &turn.owner)) else {
            return Err("Codex retirement unavailable".into());
        };
        if !matches!(&row.record, HostedRecord::Known(record)
            if record.state == HostedState::Retired && record.owner == turn.owner
                && record.execution_nonce == old.execution_nonce)
        {
            return Err("Codex retirement changed".into());
        }
        retired = Some(row);
    }
    let child = if needs_child {
        let row = retired.as_ref();
        let thread = (turn.channel_id, row.and_then(|row| row.session_key()));
        Some(
            (turn.endpoint.codex_child(&turn.owner, thread, row)?)
                .ok_or("child launch requires parent authority")?,
        )
    } else {
        child
    };
    let turn = &CodexHostedTurn {
        session_id: turn.session_id.filter(|_| !replacing),
        row: retired.as_ref().map(|row| &row.record).or(turn.row),
        ..turn.clone()
    };
    let prepare = |prepared: &PreparedIncarnation, observed: Option<&HostedRecord>, previous| {
        if turn.bootstrap {
            let channel = crate::services::codex_tui::canary::CANARY_CHANNEL;
            if let Some(refusal) = super::fresh_start::writer_refusal(channel) {
                return Err(format!("hosted bootstrap: {refusal}"));
            }
        }
        pane_command(
            settings,
            prepared,
            (&launchable, &overlay, &home),
            turn,
            observed,
            previous,
        )
    };
    #[cfg(unix)]
    if !replacing
        && let Some(observed) = &retired
        && let Some(operator) = runtime
            .block_on(resume_plan::load_operator_target_pg(turn.pool, observed))
            .map_err(|error| error.to_string())?
    {
        if child.is_some() {
            return Err("operator resume cannot create a fresh child".into());
        }
        let root = home.join("sessions");
        let start =
            restart_intent::operator_resume(turn, &overlay.profile_id, &root, &operator.target)?;
        let target = operator.target.clone();
        let native = target.source.session_id.clone();
        let checked = start.clone();
        let preparation = ResumePreparation {
            observed: observed.clone(),
            recheck: Box::new(move |_| {
                crate::services::hosted_launch::operator_codex_start(&target).as_ref()
                    == Ok(&checked)
            }),
            plan: resume_plan::Preparation {
                clear_generation: operator.target.clear_generation,
                clear_token: operator.target.clear_token,
                original: None,
                target: None,
                pin: None,
                spent: None,
                deadline: chrono::Utc::now() + chrono::TimeDelta::seconds(180),
                profile: overlay.profile_id.clone(),
                operator: Some(operator),
            },
        };
        let launch = HostedLaunchRequest {
            child: None,
            endpoint: Some(turn.endpoint.clone()),
            owner: turn.owner.clone(),
            channel_id: Some(turn.channel_id),
            expected_native_session_id: Some(native),
            resume: true,
            provider_root: Some(root),
            resume_start: Some(start),
        };
        let prepare = Box::new(|prepared: &PreparedIncarnation, _: &HostedRecord| {
            prepare(prepared, None, None)
        });
        return launched(open(launch, prepare, Some(preparation)));
    }
    let root = home.join("sessions");
    let moved = <T as Seat>::moved(turn.channel_id);
    let start = restart_intent::resume_of(turn, moved, || ports.effort_resume(), &root)?;
    let (mut launch, fallback) = launch_of(turn, Some(root), start);
    launch.child = child;
    let prepare = Box::new(
        |incarnation: &PreparedIncarnation, observed: &HostedRecord| {
            if incarnation.context.resume_start.is_some() && turn.row != Some(observed) {
                return Err("Codex restart predecessor changed".into());
            }
            prepare(incarnation, Some(observed), fallback)
        },
    );
    launched(open(launch, prepare, None))
}

fn pane_command(
    mut settings: TurnSettings<'_>,
    prepared: &PreparedIncarnation,
    (launchable, overlay, home): (
        &CodexHostedLaunchable,
        &crate::services::provider_auth_profile::ProviderAuthOverlay,
        &Path,
    ),
    turn: &CodexHostedTurn<'_>,
    observed: Option<&HostedRecord>,
    previous: Option<Previous>,
) -> Result<HostedLaunchCommand, String> {
    let context = &prepared.context;
    if context.launch_mode == "fresh"
        && context.resume_start.is_none()
        && context.expected_native_session_id.is_none()
        && let Some(token) = turn.cancel.as_ref()
        && let Some((instructions, _)) = token.fallback_instructions_with_pairs(
            ProviderKind::Codex,
            settings.options.developer_instructions.as_deref(),
            turn.channel_id,
            previous
                .zip(observed)
                .and_then(|(prior, row)| prior.recheck(turn, row, context))
                .as_ref()
                .map(|(id, path)| (id.as_str(), path.as_deref())),
        )
    {
        settings.options.developer_instructions = Some(instructions);
        settings.snapshot = evidence::LaunchOptionsSnapshot::of(&settings.options);
    }
    let resume = context
        .resume_start
        .as_ref()
        .and(context.expected_native_session_id.as_deref());
    let options = settings.options.with_resume_session_id(resume);
    let command = prepare_codex_hosted_launch(prepared, launchable, &options, overlay, home)?;
    evidence::write_snapshot(
        settings.logical,
        &settings.snapshot,
        &context.execution_nonce,
    )?;
    Ok(command)
}

pub(crate) fn hook_logged(channel: u64, logical: &str, nonce: &str) -> Result<bool, String> {
    let events = binding_events_since(channel, 0)
        .map_err(|error| format!("hosted turn: binding log unreadable: {error}"))?;
    Ok(events.iter().any(|event| {
        event.tmux_session == logical && event.execution_nonce.as_deref() == Some(nonce)
    }))
}

pub(crate) fn prompt_logged(channel: u64, logical: &str, nonce: &str) -> Result<bool, String> {
    if execution_source(channel, logical, nonce).is_some() {
        return Ok(true);
    }
    match hook_logged(channel, logical, nonce)? {
        false => Ok(false),
        true => Err("codex execution logged no started source".into()),
    }
}

fn logged_source(turn: &CodexHostedTurn<'_>, nonce: &str) -> Option<SourceId> {
    execution_source(turn.channel_id, &turn.owner.logical_key, nonce)
}

pub fn verified_start(channel: u64, logical: &str, nonce: &str) -> Result<(SourceId, u64), String> {
    let source = execution_source(channel, logical, nonce).ok_or("Codex launch binding pending")?;
    let context =
        crate::services::tui_prompt_dedupe::binding_context::execution_context("codex", nonce)?;
    if context.channel_id != Some(channel) || context.tmux_session != logical {
        return Err("Codex launch ownership changed".into());
    }
    let offset = crate::services::tui_prompt_dedupe::binding_context::hosted_resume::start_offset(
        &context, &source,
    )?;
    Ok((source, offset))
}

fn execution_source(channel: u64, logical: &str, nonce: &str) -> Option<SourceId> {
    let events = binding_events_since(channel, 0).ok()?;
    let moved = |event: &_| !matches!(event, BindingTarget::Rejected { .. });
    let latest = events
        .into_iter()
        .rev()
        .filter(|event| event.tmux_session == logical)
        .find(|event| moved(&event.new))?;
    let own = latest.provider == "codex"
        && latest.execution_nonce.as_deref() == Some(nonce)
        && latest.cause == match crate::services::tui_prompt_dedupe::binding_context::hosted_resume::pending_start(nonce).ok()? {
            Some(_) => BindingCause::Resume,
            None => BindingCause::Startup,
        };
    match latest.new {
        BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } if own => {
            Some(source)
        }
        _ => None,
    }
}

fn current_record(
    turn: &CodexHostedTurn<'_>,
    runtime: &Handle,
    nonce: &str,
) -> Result<HostedExecution, String> {
    crate::services::claude::hosted_turn::load_execution_for_nonce(
        runtime,
        turn.pool,
        &turn.owner,
        nonce,
        |_| true,
    )
}

pub fn capture_codex_start(nonce: &str, source: &Path) -> Option<HostedTurnStart> {
    use std::os::unix::fs::MetadataExt;
    let (meta, read) = latest_snapshot(source)?;
    Some(HostedTurnStart {
        execution_nonce: nonce.into(),
        source: source.into(),
        file: Some((meta.dev(), meta.ino())),
        offset: meta.len(),
        prior_turn: read
            .filter(|read| read.end == NativeEnd::Open)
            .and_then(|read| read.turn),
        submitted_at: None,
    })
}

fn owned_hold(reason: &'static str) -> SubmissionError {
    crate::services::claude_tui::owner_input::vetoed(reason);
    SubmissionError::Legacy(format!("hosted turn: {reason}"))
}

#[cfg(any(test, feature = "test-support"))]
pub fn launch_of_for_test(
    turn: &CodexHostedTurn<'_>,
    provider_root: Option<&Path>,
    ports: &dyn CodexHostedPorts,
    _owner_port: OwnerPort,
) -> Result<HostedLaunchRequest, String> {
    let root = provider_root.map(|home| home.join("sessions"));
    let start = match root.as_deref() {
        Some(root) => restart_intent::resume_of(turn, None, || ports.effort_resume(), root)?,
        None => StartIntent::Fresh,
    };
    Ok(launch_of(turn, root, start).0)
}

#[cfg(any(test, feature = "test-support"))]
pub fn pane_command_for_test(
    turn: &CodexHostedTurn<'_>,
    prepared: &PreparedIncarnation,
    launch: (
        &CodexHostedLaunchable,
        &crate::services::provider_auth_profile::ProviderAuthOverlay,
        &Path,
    ),
) -> Result<HostedLaunchCommand, String> {
    let root = launch.2.join("sessions");
    let previous = match restart_intent::resume_of(turn, None, || Ok(None), &root)? {
        StartIntent::Fallback(previous) => Some(previous),
        _ => None,
    };
    pane_command(
        TurnSettings::new(turn),
        prepared,
        launch,
        turn,
        turn.row,
        previous,
    )
}

#[cfg(any(test, feature = "test-support"))]
pub fn logged_source_for_test(turn: &CodexHostedTurn<'_>, nonce: &str) -> Option<SourceId> {
    logged_source(turn, nonce)
}

#[cfg(any(test, feature = "test-support"))]
pub fn record_launch_for_test(
    logical: &str,
    nonce: &str,
    mut options: CodexLaunchOptions,
) -> Result<(), String> {
    options.reasoning_effort = super::effort::resolve(options.reasoning_effort.as_deref(), None);
    evidence::write_snapshot(
        logical,
        &evidence::LaunchOptionsSnapshot::of(&options),
        nonce,
    )
}

#[cfg(any(test, feature = "test-support"))]
pub fn options_kept_for_test(turn: &CodexHostedTurn<'_>, nonce: &str) -> Result<(), String> {
    TurnSettings::new(turn).kept(nonce)
}

fn warn_release(logical: &str, released: HoldRelease) {
    match released {
        HoldRelease::Released => {}
        HoldRelease::NotDurable(error) => tracing::warn!(
            logical, %error, "hosted turn: input hold removed; the removal may not survive a crash"
        ),
        HoldRelease::Kept(error) => {
            tracing::warn!(logical, %error, "hosted turn: input hold kept; later prompts stay held")
        }
    }
}

fn release_closed_hold(logical: &str, nonce: &str) {
    warn_release(logical, release_hold(nonce));
}

fn first_prompt<T: CodexSeat>(
    turn: &CodexHostedTurn<'_>,
    runtime: &Handle,
    ports: &dyn CodexHostedPorts,
    nonce: &str,
    lineage: Lineage,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    let created = matches!(lineage, Lineage::Created | Lineage::Replaced { .. });
    let submitted = crate::services::claude_tui::owner_input::dispatch_owned_or_direct(
        lineage,
        |hook, lineage| {
            let record = current_record(turn, runtime, nonce)?;
            first_input::submit_owned::<T>(turn, hook, lineage, &record).map(Some)
        },
        |_| first_input::submit::<T>(turn, runtime, nonce),
    )?;
    let Some(submitted) = submitted else {
        return Ok(());
    };
    first_input::observe(turn, runtime, ports, nonce, created, sender, submitted)
}

use crate::services::provider::hosted_before_start::codex_observed_input as observed_input;
fn record_turn_start(cancel: Option<&CancelToken>, start: HostedTurnStart) -> Result<(), String> {
    let state = cancel.filter(|_| hosted_stop_settlement_available());
    match state.and_then(CancelToken::hosted_interrupt_state) {
        Some(state) if !state.record_turn_start(start) => {
            Err("hosted turn: the token already began another turn".into())
        }
        _ => Ok(()),
    }
}

#[cfg(unix)]
fn clear_end_effect() -> Option<clear_epoch::EffectPermit> {
    clear_epoch::current()?
        .check_epoch()
        .ok()?
        .begin_effect()
        .ok()
}

fn followup<T: CodexSeat>(
    turn: &CodexHostedTurn<'_>,
    target: Arc<T>,
    record: &HostedExecution,
    plan: Vec<TuiInputAction>,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    let logical = turn.owner.logical_key.as_str();
    let nonce = record.execution_nonce.as_str();
    #[cfg(unix)]
    if let Some(_permit) = clear_end_effect() {
        crate::services::codex_tui::execution_end::hosted::retry_successor(
            turn.channel_id,
            &turn.owner,
            nonce,
        );
    }
    let binding = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(logical)
        .filter(|binding| binding.runtime_kind == RuntimeHandoffKind::CodexTui)
        .filter(|binding| !binding.output_path.is_empty());
    let (path, session_id) = match binding.and_then(|b| Some((b.output_path, b.session_id?))) {
        Some((path, session_id)) => (std::path::PathBuf::from(path), session_id),
        None => return Err(refused(PromptRefused::NoSource)),
    };
    let meta = std::fs::metadata(&path).map_err(|_| refused(PromptRefused::NoSource))?;
    let written = match crate::services::claude_tui::owner_input::launch_hook() {
        Some(hook) => {
            use std::os::unix::fs::MetadataExt;
            let socket = record
                .location
                .as_ref()
                .map(|l| (l.socket_addr.clone(), l.pane_id.clone()));
            let (socket, pane) = socket.ok_or("hosted turn: the execution has no pane")?;
            let attempt = serde_json::json!({"host":target.host(),"owner":logical,"root":socket,
                "execution_nonce":nonce});
            let source = serde_json::json!({"kind":"existing","session_id":session_id,
                "transcript":path.display().to_string(),"file":[meta.dev(), meta.ino()],
                "offset":meta.len()});
            let (logical, nonce, path, target) = (
                logical.to_owned(),
                nonce.to_owned(),
                path.clone(),
                target.clone(),
            );
            let (cancel, channel) = (turn.cancel.clone(), turn.channel_id);
            Some(crate::services::claude_tui::owner_input::run_hosted_hook(
                hook,
                Lineage::Existing,
                attempt,
                source,
                format!("{socket}#{pane}"),
                clear_epoch::scoped_effect(move |frame: String| {
                    let written = with_composer_mutation_lock(&logical, || {
                        if crate::services::tui_input::human_frame::history::v2::scoped_source()
                            .is_some_and(|source| source.is_err())
                        {
                            return Err(owned_hold("source_unavailable"));
                        }
                        let plan = crate::services::codex_tui::input::owned_prompt_plan(&frame)?;
                        let start = capture_codex_start(&nonce, &path)
                            .ok_or_else(|| owned_hold("source_unavailable"))?;
                        followup_write(
                            (&logical, channel, &nonce),
                            cancel.as_deref(),
                            start,
                            target.as_ref(),
                            &plan,
                        )
                    })?;
                    written.ok_or_else(|| {
                        SubmissionError::Legacy(
                            "hosted turn: the input closed before its first key".into(),
                        )
                    })
                }),
            )?)
        }
        None => with_composer_mutation_lock(logical, || {
            let start = capture_codex_start(nonce, &path)
                .ok_or_else(|| refused(PromptRefused::NoSource))?;
            followup_write(
                (logical, turn.channel_id, nonce),
                turn.cancel.as_deref(),
                start,
                target.as_ref(),
                &plan,
            )
            .map_err(SubmissionError::into_legacy)
        })?,
    };
    let Some(offset) = written else {
        return Ok(());
    };
    read_reply(turn, target.as_ref(), &path, offset, session_id, sender)
}

type CheckedEpoch = (
    Option<Arc<clear_epoch::Scope>>,
    Option<clear_epoch::Checked>,
);

fn checked_epoch() -> Result<CheckedEpoch, SubmissionError> {
    let epoch_scope = clear_epoch::current();
    let checked = epoch_scope
        .as_ref()
        .map(|scope| scope.check_epoch())
        .transpose()
        .map_err(|_| owned_hold("clear_epoch_changed"))?;
    Ok((epoch_scope, checked))
}
fn followup_write(
    at: (&str, u64, &str),
    cancel: Option<&CancelToken>,
    start: HostedTurnStart,
    target: &impl CodexSeat,
    plan: &[TuiInputAction],
) -> Result<Option<u64>, SubmissionError> {
    let (path, before) = (start.source.as_path(), start.offset);
    target.admit(path).map_err(|veto| {
        owned_hold(match veto {
            Veto::Modal => "Modal",
            _ => "pane_unavailable",
        })
    })?;
    let epoch = checked_epoch()?;
    let written = write_guarded(at, cancel, epoch, target, plan, Some(start))?;
    Ok(written.then_some(before))
}

fn write_guarded(
    at: (&str, u64, &str),
    cancel: Option<&CancelToken>,
    (epoch_scope, checked): CheckedEpoch,
    target: &impl CodexSeat,
    plan: &[TuiInputAction],
    start: Option<HostedTurnStart>,
) -> Result<bool, SubmissionError> {
    let (logical, _, nonce) = at;
    let mut denied = false;
    let first = start.is_none();
    let run = observed_input(
        cancel,
        nonce,
        || start,
        || {
            let permit = match checked
                .as_ref()
                .map(|checked| checked.begin_effect())
                .transpose()
            {
                Ok(permit) => permit,
                Err(_) => {
                    denied = true;
                    return PlanRun {
                        run: InputRun::Refused(
                            crate::services::codex_tui::host_input::InputRefusal::Conflict,
                        ),
                        composer_mutated: false,
                        enter_attempted: false,
                    };
                }
            };
            let result = target.type_in(at, plan, first, cancel);
            drop(permit);
            result
        },
    );
    if let Some(scope) = epoch_scope {
        scope.finish_start();
    }
    let run = run?;
    if denied {
        release_closed_hold(logical, nonce);
        return Err(owned_hold("clear_epoch_changed"));
    }
    let run = match run {
        crate::services::provider::hosted_before_start::InputRun::Ran(run) => run,
        crate::services::provider::hosted_before_start::InputRun::Closed => {
            release_closed_hold(logical, nonce);
            if crate::services::claude_tui::owner_input::active() {
                return Err(owned_hold("input_closed"));
            }
            return Ok(false);
        }
    };
    if run.composer_untouched() {
        warn_release(logical, release_hold(nonce));
    }
    if crate::services::claude_tui::owner_input::active() && run.composer_untouched() {
        crate::services::claude_tui::owner_input::first_key_held("herdr_input_untouched");
        return Err(owned_hold("gate_refused"));
    }
    LEGACY_INPUT.result(run.run)?;
    Ok(true)
}

fn read_reply(
    turn: &CodexHostedTurn<'_>,
    target: &impl Seat,
    path: &Path,
    offset: u64,
    session_id: String,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    if let Some(token) = turn.cancel.as_deref() {
        token.observe_native_session(&session_id);
    }
    let _ = sender.send(StreamMessage::Init {
        session_id: session_id.clone(),
        raw_session_id: Some(session_id.clone()),
    });
    let settled =
        crate::services::provider::hosted_provider_terminal_only(turn.cancel.as_deref()).is_some();
    let read = crate::services::codex_tui::rollout_tail::tail_rollout_file_from_offset(
        path,
        offset,
        Some(&session_id),
        sender.clone(),
        turn.cancel.clone(),
        || {
            if settled {
                !target.gone()
            } else {
                target.alive()
            }
        },
        None,
    )?;
    let ReadOutputResult::Completed { offset } = read else {
        return Ok(());
    };
    let _ = sender.send(StreamMessage::RuntimeReady {
        handoff: RuntimeHandoff::CodexTui {
            rollout_path: path.display().to_string(),
            thread_id: Some(session_id),
            tmux_session_name: turn.owner.logical_key.clone(),
            last_offset: offset,
        },
    });
    Ok(())
}

#[cfg(all(test, unix))]
mod observed_input_tests {
    use super::*;
    use crate::services::provider::cancel_token_claude_interrupt::HOSTED_SETTLEMENT_OVERRIDE;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_codex_tail_error_never_announces_readiness_or_replaces_the_core_execution_pg() {
        use crate::services::session_host::{
            HostKind, hosted_turn_launch::tests::Rig, registry::CoreExecution,
        };
        use crate::services::tui_prompt_dedupe::binding_context::context_path;

        let hc = HostKind::HerdrCore;
        let rig = Rig::start(hc, ProviderKind::Codex, 7_583_812).await;
        rig.answers();
        rig.turn().unwrap();
        let record = rig.record();
        let core = rig.core(hc);
        let target = CoreExecution::of(&record).unwrap();
        let at = record.location.clone().unwrap();
        let context = context_path("codex", &record.execution_nonce).unwrap();
        let before = std::fs::read(&context).unwrap();
        let cancel = Arc::new(CancelToken::new());
        cancel.prepare_hosted_interrupt(ProviderKind::Codex, &record.owner);
        let row = HostedRecord::Known(Box::new(record.clone()));
        let turn = CodexHostedTurn {
            pool: &rig.pool,
            owner: record.owner.clone(),
            channel_id: rig.channel,
            endpoint: HostedLaunchEndpoint {
                execution_node: at.execution_node,
                config_key: at.endpoint_config_key,
                socket_addr: at.socket_addr,
                session_name: at.named_session,
            },
            row: Some(&row),
            session_id: None,
            prompt: "",
            working_dir: &record.owner.runtime_root,
            system_prompt: None,
            allowed_tools: &[],
            model: None,
            effort: None,
            fast_mode: None,
            compact_token_limit: None,
            cancel: Some(cancel.clone()),
            bootstrap: false,
        };
        let id = core.world().sessions[0].conversation.clone();
        for live in [true, false] {
            if !live {
                core.world().sessions[0].end(None);
            }
            let calls = core.world().calls.clone();
            let (send, received) = std::sync::mpsc::channel();
            let old = HOSTED_SETTLEMENT_OVERRIDE.replace(true);
            let result = read_reply(
                &turn,
                &target,
                context.parent().unwrap(),
                0,
                id.clone(),
                send,
            );
            HOSTED_SETTLEMENT_OVERRIDE.set(old);
            assert!(result.unwrap_err().starts_with("read Codex rollout"));
            assert!(
                !received
                    .try_iter()
                    .any(|message| matches!(message, StreamMessage::RuntimeReady { .. }))
            );
            assert!(!cancel_requested(Some(&cancel)));
            assert_eq!(core.world().calls, calls);
            assert_eq!(std::fs::read(&context).unwrap(), before);
            assert_eq!(rig.record(), record);
        }
    }

    #[test]
    fn a_followup_builds_its_turn_start_only_under_settlement() {
        let owner = HostedOwner {
            provider: "codex".into(),
            discord_token_hash: "hash".into(),
            channel_id: "1".into(),
            logical_key: "AgentDesk-codex-observed".into(),
            owner_node: "node".into(),
            runtime_root: "/tmp".into(),
        };
        let mut seen = Vec::new();
        for settled in [false, true] {
            HOSTED_SETTLEMENT_OVERRIDE.set(settled);
            let token = CancelToken::new();
            token.prepare_hosted_interrupt(ProviderKind::Codex, &owner);
            let calls = std::cell::RefCell::new(Vec::new());
            let start = || {
                calls.borrow_mut().push("start");
                None
            };
            let write = || {
                calls.borrow_mut().push("write");
                PlanRun {
                    run: InputRun::Applied,
                    composer_mutated: true,
                    enter_attempted: true,
                }
            };
            assert!(observed_input(Some(&token), "nonce", start, write).is_ok());
            seen.push(calls.into_inner());
        }
        HOSTED_SETTLEMENT_OVERRIDE.set(true);
        assert_eq!(seen, [vec!["write"], vec!["start", "write"]]);
    }
}

#[cfg(test)]
#[cfg(unix)]
mod coldstop_input_tests {
    use super::*;
    use crate::services::provider::hosted_before_start::InputPhase;

    #[test]
    fn coldstop_actual_typed_outcomes_keep_indeterminate_unsubmitted_held() {
        let owner = HostedOwner {
            provider: "codex".into(),
            discord_token_hash: "hash".into(),
            channel_id: "909".into(),
            logical_key: "AgentDesk-codex-coldtyped".into(),
            owner_node: "node".into(),
            runtime_root: "root".into(),
        };
        for (run, untouched) in [
            (
                InputRun::Refused(crate::services::codex_tui::host_input::InputRefusal::Unknown),
                true,
            ),
            (InputRun::Cancelled { confirmed: 0 }, true),
            (
                InputRun::Indeterminate {
                    confirmed: 0,
                    cause: crate::services::claude_tui::host_input::StopCause::Send(
                        "unclear paste".into(),
                    ),
                },
                false,
            ),
        ] {
            let token = CancelToken::new();
            let state = token.prepare_hosted_interrupt(ProviderKind::Codex, &owner);
            let _ = observed_input(
                Some(&token),
                "nonce",
                || None,
                || PlanRun {
                    run,
                    composer_mutated: false,
                    enter_attempted: false,
                },
            )
            .unwrap();
            assert_eq!(
                state.submission.lock().unwrap().phase(),
                if untouched {
                    InputPhase::FinishedUntouched
                } else {
                    InputPhase::MayHaveWritten
                }
            );
        }
    }
}
