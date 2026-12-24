//! A Codex turn on a Herdr pane behind the default-off `runtime.herdr_codex_turn_enabled` switch:
//! one prompt to a launch's ready composer, its hold ending only once the hook Source is bound;
//! a session core's turn shares it from its own seat and launch.

#[cfg(unix)]
pub mod busy;
mod first_input;
mod input_hold;
mod replacement;
pub use replacement::ChangedOptions;
use replacement::TurnSettings;
#[cfg(unix)]
pub mod restart_intent;
#[cfg(any(test, feature = "test-support"))]
pub use first_input::{pending_lookup_probe, submit_for_test, submit_owned_for_test};
use restart_intent::{Previous, StartIntent};

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use crate::services::session_host::thread_host::herdr_parent;
use sqlx::PgPool;
use tokio::runtime::Handle;

use super::CodexLaunchOptions;
use super::tui_session_launch::{
    CodexHerdrLaunchable, codex_herdr_home, codex_herdr_launch_admissible,
    prepare_codex_herdr_launch,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLookup, HostedOwner, HostedRecord, HostedState, resume_plan,
};
use crate::services::agent_protocol::{RuntimeHandoff, RuntimeHandoffKind, StreamMessage};
use crate::services::claude::herdr_turn::{
    Confirmed, HoldRelease, Seat, composer, gate, launched, load, not_held, release_hold,
};
use crate::services::claude_tui::guarded_outcome::SubmissionError;
use crate::services::claude_tui::owner_input::Lineage;
use crate::services::codex_tui::host_input::{InputRun, LEGACY_INPUT, PlanRun, run_herdr};
use crate::services::codex_tui::input::{
    PROMPT_READY_CANCELLED_ERROR, TuiInputAction, pane_looks_ready_for_codex_prompt,
    pane_shows_codex_interactive_modal, plan_prompt_submit, with_composer_mutation_lock,
};
use crate::services::codex_tui::warm_followup::evidence;
use crate::services::discord::session_transition::UnplacedLease;
use crate::services::herdr_launch::{
    ChildLaunchPlan, HerdrLaunch, HerdrLaunchCommand, HerdrLaunchEndpoint, HerdrLaunchHost,
    Launcher, OwnerPort, Prepare, ResumePreparation, check_child, clear_epoch,
    launch_from_predecessor, unplaced::Resolution,
};
use crate::services::provider::cancel_token_claude_interrupt::{
    HerdrTurnStart, herdr_stop_settlement_available,
};
use crate::services::provider::{
    CancelToken, ProviderKind, ReadOutputResult, cancel_requested, is_readonly_tool_policy,
};
use crate::services::session_host::{HerdrTarget, thread_launch::codex_child};
use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
use crate::services::tui_prompt_dedupe::binding_events::{
    BindingCause, BindingTarget, SourceId, binding_events_since, subscribe_binding_events,
};

const COMPOSER_READY_WAIT: Duration = Duration::from_secs(15);
const SOURCE_WAIT: Duration = Duration::from_secs(60);

/// One turn; `row` is the record the turn host read for the channel's sessions row.
#[derive(Clone)]
pub struct CodexHerdrTurn<'a> {
    pub pool: &'a PgPool,
    pub owner: HostedOwner,
    pub channel_id: u64,
    pub endpoint: HerdrLaunchEndpoint,
    pub row: Option<&'a HostedRecord>,
    pub prompt: &'a str,
    pub working_dir: &'a str,
    pub system_prompt: Option<&'a str>,
    pub allowed_tools: &'a [String],
    pub model: Option<&'a str>,
    /// The channel's saved effort; without one the environment's default applies.
    pub effort: Option<&'a str>,
    pub fast_mode: Option<bool>,
    pub compact_token_limit: Option<u64>,
    pub cancel: Option<Arc<CancelToken>>,
    /// The retired canary's bootstrap launch; its old pane must still be vacant under the fence.
    pub bootstrap: bool,
}

/// What a turn takes from its caller: the launch host and the source attach.
pub trait CodexHerdrPorts {
    fn launch_host(&self) -> Option<Arc<dyn HerdrLaunchHost>>;
    /// `Ok(bound)` once the launch's own hook source is confirmed; `Err` attached nothing.
    fn attach(
        &self,
        owner: &HostedOwner,
        record: &HostedExecution,
        source: &SourceId,
        confirmed: Confirmed<'_>,
    ) -> Result<bool, String>;
    /// `Ok` only while the reconcile reads the Bound execution as a match.
    fn confirm_bound(
        &self,
        owner: &HostedOwner,
        record: &HostedExecution,
        confirmed: Confirmed<'_>,
    ) -> Result<(), String>;
    /// The channel's transition lease for resolving `owner`'s unplaced Pending.
    fn unplaced_lease(&self, _owner: &HostedOwner) -> Result<UnplacedLease, String> {
        Err("no channel lease".into())
    }
    /// The owner runtime's side of this turn's launch and unplaced resolution.
    fn owner_port(&self) -> OwnerPort;
    fn save_settings_resume(&self, _: &HostedExecution, _: String) -> Result<String, String> {
        Err("no Codex restart owner".into())
    }
    fn cancel_settings_resume(&self, _: String) -> Result<(), String> {
        Err("no Codex restart owner".into())
    }
    fn effort_resume(&self) -> Result<Option<restart_intent::EffortResume>, String> {
        Ok(None)
    }
}

/// A Codex pane's own answers around one prompt. Without an override its host takes a paste and
/// Enter at once also in a blocked session, so no screen is read and no input hold is kept.
pub(crate) trait CodexSeat: Seat {
    /// Waits for a composer that takes a prompt, which `owned` judges for the owner's input.
    fn composer_ready(
        &self,
        _cancel: Option<&CancelToken>,
        _working_dir: &str,
        _owned: bool,
    ) -> Result<(), SubmissionError> {
        Ok(())
    }
    /// Judges, once, the screen the owner's later input is typed on.
    fn composer_open(&self, _working_dir: &str) -> Result<(), SubmissionError> {
        Ok(())
    }
    /// Records a prompt the composer may keep; the id names it to its release.
    fn hold(
        &self,
        _at: (&str, &str),
        _prompt: &str,
        _source: Option<(&Path, u64)>,
    ) -> Result<String, String> {
        Ok(String::new())
    }
    /// Types one prompt to execution `at` (logical session, channel, nonce); `first` when this
    /// turn started it.
    fn type_in(
        &self,
        at: (&str, u64, &str),
        plan: &[TuiInputAction],
        first: bool,
        cancel: Option<&CancelToken>,
    ) -> PlanRun;
}

impl CodexSeat for HerdrTarget {
    fn composer_ready(
        &self,
        cancel: Option<&CancelToken>,
        working_dir: &str,
        owned: bool,
    ) -> Result<(), SubmissionError> {
        let screen = composer_ready(self, cancel, COMPOSER_READY_WAIT, working_dir)
            .inspect_err(|reason| crate::services::claude_tui::owner_input::vetoed(reason))?;
        if owned {
            owned_admission(&screen)
        } else {
            Ok(())
        }
    }

    fn composer_open(&self, working_dir: &str) -> Result<(), SubmissionError> {
        owned_composer(self, working_dir)
    }

    fn hold(
        &self,
        (logical, nonce): (&str, &str),
        prompt: &str,
        source: Option<(&Path, u64)>,
    ) -> Result<String, String> {
        input_hold::record(logical, nonce, prompt, source)
    }

    fn type_in(
        &self,
        _: (&str, u64, &str),
        plan: &[TuiInputAction],
        _: bool,
        cancel: Option<&CancelToken>,
    ) -> PlanRun {
        run_herdr(self, plan, cancel)
    }
}

/// Why a pane took no prompt; nothing was written to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PromptRefused {
    /// No attached source names a session and a rollout for the pane.
    NoSource,
    /// The turn's launch options are not the ones the pane was launched with, or none were kept.
    LaunchOptionsChanged,
}

fn refused(why: PromptRefused) -> String {
    format!("herdr turn: codex prompt refused: {why:?}")
}

pub fn execute(
    turn: CodexHerdrTurn<'_>,
    ports: &dyn CodexHerdrPorts,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    execute_planned(turn, None, ports, sender)
}

pub fn execute_planned(
    turn: CodexHerdrTurn<'_>,
    child: Option<ChildLaunchPlan>,
    ports: &dyn CodexHerdrPorts,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    let pool = turn.pool;
    let launcher = || {
        let runtime = Handle::try_current().map_err(|error| format!("herdr turn: {error}"))?;
        let host = ports.launch_host().ok_or("herdr turn: no launch host")?;
        let start = move |launch: HerdrLaunch, prepare: Prepare<'_>, resume| {
            let started = launch_from_predecessor(pool, launch, prepare, host.clone(), resume);
            runtime.block_on(started)
        };
        Ok(Box::new(start) as _)
    };
    let pending = |turn: &CodexHerdrTurn<'_>, record: &HostedExecution, kept: Kept<'_>| {
        kept()?;
        pending_launch(turn, ports, record)
    };
    execute_on::<HerdrTarget>(turn, child, ports, sender, &launcher, &pending)
}

/// Refuses a turn whose options are not the ones its execution was launched with.
pub(crate) type Kept<'a> = &'a dyn Fn() -> Result<(), String>;
/// Looks at the Pending execution of the turn's row: `true` when the first prompt goes to it,
/// `false` once it ended and the turn starts another.
pub(crate) type LookPending<'a> =
    &'a dyn Fn(&CodexHerdrTurn<'_>, &HostedExecution, Kept<'_>) -> Result<bool, String>;

/// One turn on the host whose seat is `T` and whose executions `launcher` starts.
pub(crate) fn execute_on<T: CodexSeat>(
    turn: CodexHerdrTurn<'_>,
    child: Option<ChildLaunchPlan>,
    ports: &dyn CodexHerdrPorts,
    sender: Sender<StreamMessage>,
    launcher: Launcher<'_>,
    pending: LookPending<'_>,
) -> Result<(), String> {
    check_child(
        child.as_ref(),
        &turn.owner,
        &turn.endpoint,
        turn.row,
        true,
        "child predecessor changed",
    )?;
    let runtime = Handle::try_current().map_err(|error| format!("herdr turn: {error}"))?;
    let _launching = clear_epoch::Launching::enter(&turn.owner)?;
    #[cfg(unix)]
    let attempt = crate::services::codex_tui::execution_end::attempt::begin(
        Some(turn.channel_id),
        Some(&turn.owner.logical_key),
    );
    // The turn takes its stop state before launch, so a stop is recorded whatever the switch says;
    // a stop that cancelled it first, or another turn's state, leaves it to write nothing.
    crate::services::provider::herdr_before_start::prepare_interrupt(
        ProviderKind::Codex,
        &turn.owner,
        turn.cancel.as_deref(),
        PROMPT_READY_CANCELLED_ERROR,
    )?;
    crate::services::provider::herdr_before_start::observed_execution(
        turn.cancel.as_deref(),
        || {
            let bound;
            let mut turn = turn.clone();
            if let Some(HostedRecord::Known(record)) = turn.row
                && matches!(record.state, HostedState::Bound | HostedState::Pending)
                && let Some(record) = input_hold::admit_next(&turn, &runtime, ports, record)?
            {
                bound = HostedRecord::Known(Box::new(record));
                turn.row = Some(&bound);
            }
            let settings = TurnSettings::new(&turn);
            let (nonce, lineage) = match turn.row {
                Some(HostedRecord::Known(record)) if record.state == HostedState::Bound => {
                    let target = T::of(record)?;
                    ports.confirm_bound(&turn.owner, record, &|| target.confirmed())?;
                    let plan = plan_prompt_submit(turn.prompt)?;
                    let Some(previous) = settings.replacement(record)? else {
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
                    return Err("herdr turn: unreadable hosted record".into());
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
pub fn launch_options(turn: &CodexHerdrTurn<'_>) -> CodexLaunchOptions {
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

fn launch_of(
    turn: &CodexHerdrTurn<'_>,
    provider_root: Option<PathBuf>,
    start: StartIntent,
) -> (HerdrLaunch, Option<Previous>) {
    let (resume, previous) = match start {
        StartIntent::Fresh => (None, None),
        StartIntent::Resume(id, start) => (Some((id, start)), None),
        StartIntent::Fallback(previous) => (None, Some(previous)),
    };
    let (native, resume_start) = resume.unzip();
    let launch = HerdrLaunch {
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

/// A new execution; hooks and daemon isolation are judged before its Pending row is written.
fn fresh_launch<T: Seat>(
    turn: &CodexHerdrTurn<'_>,
    runtime: &Handle,
    ports: &dyn CodexHerdrPorts,
    (settings, previous, child): (
        TurnSettings<'_>,
        Option<replacement::Replacement<'_>>,
        Option<ChildLaunchPlan>,
    ),
    launcher: Launcher<'_>,
) -> Result<String, String> {
    let needs_child = herdr_parent(turn.channel_id)?.is_some() && child.is_none();
    if needs_child
        && previous.is_none()
        && !matches!(turn.row, Some(HostedRecord::Known(record)) if record.state == HostedState::Pending)
    {
        return Err("child launch requires parent authority".into());
    }
    let launchable = codex_herdr_launch_admissible()
        .map_err(|refused| format!("codex herdr launch refused: {refused:?}"))?;
    let open = launcher()?;
    let logical = &turn.owner.logical_key;
    let overlay = crate::services::discord::org_schema::overlay_from_tmux_session(
        ProviderKind::Codex,
        logical,
    )?;
    let home = codex_herdr_home(&overlay).ok_or("codex herdr launch: no Codex home")?;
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
            codex_child(&turn.owner, thread, (&turn.endpoint, row))?
                .ok_or("child launch requires parent authority")?,
        )
    } else {
        child
    };
    let turn = &CodexHerdrTurn {
        row: retired.as_ref().map(|row| &row.record).or(turn.row),
        ..turn.clone()
    };
    let prepare = |prepared: &PreparedIncarnation, observed: Option<&HostedRecord>, previous| {
        if turn.bootstrap {
            let channel = crate::services::codex_tui::canary::CANARY_CHANNEL;
            if let Some(refusal) = super::fresh_start::writer_refusal(channel) {
                return Err(format!("herdr bootstrap: {refusal}"));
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
                crate::services::herdr_launch::operator_codex_start(&target).as_ref()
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
        let launch = HerdrLaunch {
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
    let cleared_since = |at| {
        runtime
            .block_on(resume_plan::cleared_since_pg(turn.pool, &turn.owner, at))
            .map_err(|error| format!("codex resume: clear boundary unreadable: {error}"))
    };
    let start = restart_intent::resume_of(turn, || ports.effort_resume(), &cleared_since, &root)?;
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

/// The pane command of `prepared`: a resume names the exact thread its incarnation expects, a
/// fresh launch names none. Its options are kept before the Pending row, for each later prompt.
fn pane_command(
    mut settings: TurnSettings<'_>,
    prepared: &PreparedIncarnation,
    (launchable, overlay, home): (
        &CodexHerdrLaunchable,
        &crate::services::provider_auth_profile::ProviderAuthOverlay,
        &Path,
    ),
    turn: &CodexHerdrTurn<'_>,
    observed: Option<&HostedRecord>,
    previous: Option<Previous>,
) -> Result<HerdrLaunchCommand, String> {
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
    let command = prepare_codex_herdr_launch(prepared, launchable, &options, overlay, home)?;
    evidence::write_snapshot(
        settings.logical,
        &settings.snapshot,
        &context.execution_nonce,
    )?;
    Ok(command)
}

/// Whether the first prompt goes to a Pending execution: it never reached that one's composer, no
/// hook of it is logged and no hold is left. A pane without evidence is only probed again, never
/// created; one that never came to exist is retired for a new launch.
fn pending_launch(
    turn: &CodexHerdrTurn<'_>,
    ports: &dyn CodexHerdrPorts,
    record: &HostedExecution,
) -> Result<bool, String> {
    let runtime = &Handle::try_current().map_err(|error| format!("herdr turn: {error}"))?;
    let nonce = &record.execution_nonce;
    if hook_logged(turn.channel_id, &turn.owner.logical_key, nonce)? {
        return Err(format!(
            "herdr turn: pending codex execution {nonce} already took its first prompt"
        ));
    }
    if record.location.is_none() && record.expected.is_none() {
        let resolved = crate::services::claude::herdr_turn::resolve_unplaced_for_turn(
            runtime,
            turn.pool,
            &turn.owner,
            nonce,
            &turn.endpoint,
            (
                ports.launch_host().ok_or("herdr turn: no launch host")?,
                ports.owner_port(),
            ),
            ports.unplaced_lease(&turn.owner),
        )?;
        return Ok(resolved != Resolution::Retired);
    }
    if record.expected.is_none() {
        let host = ports.launch_host().ok_or("herdr turn: no launch host")?;
        let (launch, _) = launch_of(turn, None, StartIntent::Fresh);
        crate::services::claude::herdr_turn::reprobe_pending_pane(
            runtime, turn.pool, launch, host,
        )?;
    }
    Ok(true)
}

/// Whether any hook of execution `nonce` reached the pane's log; Codex sends its first hook only
/// with the first prompt. An unreadable log counts as one.
pub(crate) fn hook_logged(channel: u64, logical: &str, nonce: &str) -> Result<bool, String> {
    let events = binding_events_since(channel, 0)
        .map_err(|error| format!("herdr turn: binding log unreadable: {error}"))?;
    Ok(events.iter().any(|event| {
        event.tmux_session == logical && event.execution_nonce.as_deref() == Some(nonce)
    }))
}

/// The source execution `nonce`'s own startup/resume hook recorded, while it is the pane's
/// latest record; refusal audits do not move the pane.
fn logged_source(turn: &CodexHerdrTurn<'_>, nonce: &str) -> Option<SourceId> {
    execution_source(turn.channel_id, &turn.owner.logical_key, nonce)
}

pub fn verified_start(channel: u64, logical: &str, nonce: &str) -> Result<(SourceId, u64), String> {
    let source = execution_source(channel, logical, nonce).ok_or("Codex launch binding pending")?;
    let context =
        crate::services::tui_prompt_dedupe::binding_context::execution_context("codex", nonce)?;
    if context.channel_id != Some(channel) || context.tmux_session != logical {
        return Err("Codex launch ownership changed".into());
    }
    let offset = crate::services::tui_prompt_dedupe::binding_context::herdr_resume::start_offset(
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
        && latest.cause == match crate::services::tui_prompt_dedupe::binding_context::herdr_resume::pending_start(nonce).ok()? {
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

/// The row's execution while it is still `nonce`'s.
fn current_record(
    turn: &CodexHerdrTurn<'_>,
    runtime: &Handle,
    nonce: &str,
) -> Result<HostedExecution, String> {
    crate::services::claude::herdr_turn::load_execution_for_nonce(
        runtime,
        turn.pool,
        &turn.owner,
        nonce,
        |_| true,
    )
}
/// Polls the pane until Codex's composer is ready and returns that screen. A modal waits on a
/// person, so it stops the turn at once; a cancel or the deadline stops it too, nothing written.
fn composer_ready(
    target: &HerdrTarget,
    cancel: Option<&CancelToken>,
    wait: Duration,
    working_dir: &str,
) -> Result<String, String> {
    use std::ops::ControlFlow;
    composer::wait_for(cancel, wait, || match target.capture(-80) {
        Some(screen) => {
            if let Some(error) = startup_prompt_error(&screen, working_dir) {
                ControlFlow::Break(Err(error))
            } else if pane_looks_ready_for_codex_prompt(&screen) {
                ControlFlow::Break(Ok(screen))
            } else if pane_shows_codex_interactive_modal(&screen) {
                ControlFlow::Break(Err("herdr turn: a codex modal holds the composer".into()))
            } else {
                ControlFlow::Continue(())
            }
        }
        None => ControlFlow::Continue(()),
    })
    .unwrap_or_else(|stop| {
        Err(match stop {
            composer::WaitStop::Cancelled => PROMPT_READY_CANCELLED_ERROR.to_string(),
            composer::WaitStop::TimedOut => {
                "herdr turn: the codex composer did not become ready".into()
            }
        })
    })
}

fn startup_prompt_error(screen: &str, working_dir: &str) -> Option<String> {
    let (reason, remedy) = crate::services::codex_tui::input::modal::startup_modal(screen)?;
    Some(format!(
        "Codex startup blocked by {reason} dialog in {working_dir}. {remedy}"
    ))
}

fn owned_hold(reason: &'static str) -> SubmissionError {
    crate::services::claude_tui::owner_input::vetoed(reason);
    SubmissionError::Legacy(format!("herdr turn: {reason}"))
}

fn owned_composer(target: &HerdrTarget, working_dir: &str) -> Result<(), SubmissionError> {
    let capture = target
        .capture_ansi(-80)
        .ok_or_else(|| owned_hold("capture_unavailable"))?;
    if let Some(error) = startup_prompt_error(&capture, working_dir) {
        crate::services::claude_tui::owner_input::vetoed("startup_modal");
        return Err(SubmissionError::Legacy(error));
    }
    owned_admission(&capture)
}

fn owned_admission(capture: &str) -> Result<(), SubmissionError> {
    use crate::services::codex_tui::busy_inject::{Veto, admit};
    admit(capture, true).map_err(|veto| {
        owned_hold(if veto == Veto::Modal {
            "Modal"
        } else {
            "capture_unavailable"
        })
    })
}

/// The launch of `turn`, for tests outside this module.
#[cfg(any(test, feature = "test-support"))]
pub fn launch_of_for_test(
    turn: &CodexHerdrTurn<'_>,
    provider_root: Option<&Path>,
    ports: &dyn CodexHerdrPorts,
    _owner_port: OwnerPort,
) -> Result<HerdrLaunch, String> {
    let root = provider_root.map(|home| home.join("sessions"));
    let start = match root.as_deref() {
        Some(root) => {
            restart_intent::resume_of(turn, || ports.effort_resume(), &|_| Ok(false), root)?
        }
        None => StartIntent::Fresh,
    };
    Ok(launch_of(turn, root, start).0)
}

/// The pane command of `prepared`, for tests outside this module.
#[cfg(any(test, feature = "test-support"))]
pub fn pane_command_for_test(
    turn: &CodexHerdrTurn<'_>,
    prepared: &PreparedIncarnation,
    launch: (
        &CodexHerdrLaunchable,
        &crate::services::provider_auth_profile::ProviderAuthOverlay,
        &Path,
    ),
) -> Result<HerdrLaunchCommand, String> {
    let root = launch.2.join("sessions");
    let previous = match restart_intent::resume_of(turn, || Ok(None), &|_| Ok(false), &root)? {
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

/// The Source execution `nonce`'s own hook recorded, for tests outside this module.
#[cfg(any(test, feature = "test-support"))]
pub fn logged_source_for_test(turn: &CodexHerdrTurn<'_>, nonce: &str) -> Option<SourceId> {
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

/// The launch-options check of a later prompt, for tests outside this module.
#[cfg(any(test, feature = "test-support"))]
pub fn options_kept_for_test(turn: &CodexHerdrTurn<'_>, nonce: &str) -> Result<(), String> {
    TurnSettings::new(turn).kept(nonce)
}

#[cfg(all(test, unix))]
pub(super) mod verified_support {
    use super::*;
    pub(in crate::services::codex) fn verified_composer_for_test(
        target: &HerdrTarget,
        wait: Duration,
    ) -> Result<String, String> {
        composer_ready(target, None, wait, ".")
    }

    pub(in crate::services::codex) fn verified_read_for_test(
        turn: &CodexHerdrTurn<'_>,
        target: &HerdrTarget,
        path: &Path,
        sender: Sender<StreamMessage>,
    ) -> Result<(), String> {
        read_reply(
            turn,
            target,
            path,
            0,
            "81280700-0000-0000-0000-000000000001".into(),
            sender,
        )
    }
}

fn warn_release(logical: &str, released: HoldRelease) {
    match released {
        HoldRelease::Released => {}
        HoldRelease::NotDurable(error) => tracing::warn!(
            logical, %error, "herdr turn: input hold removed; the removal may not survive a crash"
        ),
        HoldRelease::Kept(error) => {
            tracing::warn!(logical, %error, "herdr turn: input hold kept; later prompts stay held")
        }
    }
}

fn release_closed_hold(logical: &str, nonce: &str) {
    warn_release(logical, release_hold(nonce));
}

/// A test's recorded Codex execution handed to the owner hook on this thread, unobserved.
#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn owned_first_prompt_for_tests(
    turn: &CodexHerdrTurn<'_>,
    record: &HostedExecution,
    lineage: Lineage,
) -> Result<(), String> {
    let hook = crate::services::claude_tui::owner_input::launch_hook().ok_or("no owner hook")?;
    first_input::submit_owned::<HerdrTarget>(turn, hook, lineage, record).map(drop)
}

/// The first prompt of execution `nonce`: one gated write on a ready composer, then its own hook
/// Source, the attach, the hold's end and the new rollout from its start.
fn first_prompt<T: CodexSeat>(
    turn: &CodexHerdrTurn<'_>,
    runtime: &Handle,
    ports: &dyn CodexHerdrPorts,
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

use crate::services::provider::herdr_before_start::codex_observed_input as observed_input;
/// Records where this token's turn began, under settlement only; a second, different start refuses.
fn record_turn_start(cancel: Option<&CancelToken>, start: HerdrTurnStart) -> Result<(), String> {
    let state = cancel.filter(|_| herdr_stop_settlement_available());
    match state.and_then(CancelToken::herdr_interrupt_state) {
        Some(state) if !state.record_turn_start(start) => {
            Err("herdr turn: the token already began another turn".into())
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

/// A later prompt to a Bound execution: its match, source, launch options and an empty ready
/// composer are confirmed before one gated write. Only a submitted write ends its hold at once.
fn followup<T: CodexSeat>(
    turn: &CodexHerdrTurn<'_>,
    target: Arc<T>,
    record: &HostedExecution,
    plan: Vec<TuiInputAction>,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    let logical = turn.owner.logical_key.as_str();
    let nonce = record.execution_nonce.as_str();
    #[cfg(unix)]
    if let Some(_permit) = clear_end_effect() {
        crate::services::codex_tui::execution_end::herdr::retry_successor(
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
    let hook = crate::services::claude_tui::owner_input::launch_hook();
    if hook.is_none() {
        target
            .composer_ready(turn.cancel.as_deref(), turn.working_dir, false)
            .map_err(SubmissionError::into_legacy)?;
    }
    let meta = std::fs::metadata(&path).map_err(|_| refused(PromptRefused::NoSource))?;
    let before = Arc::new(AtomicU64::new(meta.len()));
    match hook {
        // The owner waiting on this thread writes the prompt as its own effect.
        Some(hook) => {
            use std::os::unix::fs::MetadataExt;
            let socket = record
                .location
                .as_ref()
                .map(|l| (l.socket_addr.clone(), l.pane_id.clone()));
            let (socket, pane) = socket.ok_or("herdr turn: the execution has no pane")?;
            let attempt = serde_json::json!({"host":target.host(),"owner":logical,"root":socket,
                "execution_nonce":nonce});
            let source = serde_json::json!({"kind":"existing","session_id":session_id,
                "transcript":path.display().to_string(),"file":[meta.dev(), meta.ino()],
                "offset":meta.len()});
            let (logical, nonce, path, target, start) = (
                logical.to_owned(),
                nonce.to_owned(),
                path.clone(),
                target.clone(),
                before.clone(),
            );
            let (cancel, channel) = (turn.cancel.clone(), turn.channel_id);
            let working_dir = turn.working_dir.to_owned();
            hook(
                Lineage::Existing,
                attempt,
                source,
                Some(format!("{socket}#{pane}")),
                Box::new(clear_epoch::scoped_effect(move |frame| {
                    let written = with_composer_mutation_lock(&logical, || {
                        if cancel_requested(cancel.as_deref()) {
                            return Err(owned_hold("cancelled"));
                        }
                        target.composer_open(&working_dir)?;
                        if crate::services::tui_input::human_frame::history::v2::scoped_source()
                            .is_some_and(|source| source.is_err())
                        {
                            return Err(owned_hold("source_unavailable"));
                        }
                        let plan = crate::services::codex_tui::input::owned_prompt_plan(&frame)?;
                        let at = std::fs::metadata(&path)
                            .map_err(|_| owned_hold("source_unavailable"))?
                            .len();
                        start.store(at, Ordering::SeqCst);
                        let at = (path.as_path(), at);
                        followup_write(
                            (&logical, channel, &nonce),
                            cancel.as_deref(),
                            at,
                            target.as_ref(),
                            (&frame, &plan),
                        )
                    })?;
                    match written {
                        true => Ok(()),
                        false => Err("herdr turn: the input closed before its first key"
                            .to_string()
                            .into()),
                    }
                })),
            )?;
        }
        None => {
            let written = with_composer_mutation_lock(logical, || {
                let at = std::fs::metadata(&path)
                    .map_err(|_| refused(PromptRefused::NoSource))?
                    .len();
                before.store(at, Ordering::SeqCst);
                let at = (path.as_path(), at);
                followup_write(
                    (logical, turn.channel_id, nonce),
                    turn.cancel.as_deref(),
                    at,
                    target.as_ref(),
                    (turn.prompt, &plan),
                )
                .map_err(SubmissionError::into_legacy)
            })?;
            if !written {
                return Ok(());
            }
        }
    }
    let before = before.load(Ordering::SeqCst);
    read_reply(turn, target.as_ref(), &path, before, session_id, sender)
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
    (path, before): (&std::path::Path, u64),
    target: &impl CodexSeat,
    (prompt, plan): (&str, &[TuiInputAction]),
) -> Result<bool, SubmissionError> {
    let epoch = checked_epoch()?;
    target.hold((at.0, at.2), prompt, Some((path, before)))?;
    write_guarded(at, cancel, epoch, target, plan, Some((path, before)))
}
fn write_guarded(
    at: (&str, u64, &str),
    cancel: Option<&CancelToken>,
    (epoch_scope, checked): CheckedEpoch,
    target: &impl CodexSeat,
    plan: &[TuiInputAction],
    start: Option<(&Path, u64)>,
) -> Result<bool, SubmissionError> {
    let (logical, _, nonce) = at;
    let followup = start.is_some();
    #[cfg(any(test, feature = "test-support"))]
    crate::services::provider::herdr_before_start::test_input_boundary(cancel);
    let mut denied = false;
    let run = observed_input(
        cancel,
        nonce,
        || {
            start.map(|(path, offset)| HerdrTurnStart {
                offset,
                ..HerdrTurnStart::at_end_of(nonce, path, None)
            })
        },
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
            let result = target.type_in(at, plan, !followup, cancel);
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
        crate::services::provider::herdr_before_start::InputRun::Ran(run) => run,
        crate::services::provider::herdr_before_start::InputRun::Closed => {
            release_closed_hold(logical, nonce);
            if crate::services::claude_tui::owner_input::active() {
                return Err(owned_hold("input_closed"));
            }
            return Ok(false);
        }
    };
    if (followup && run.run == InputRun::Applied) || run.composer_untouched() {
        warn_release(logical, release_hold(nonce));
    }
    if crate::services::claude_tui::owner_input::active() && run.composer_untouched() {
        crate::services::claude_tui::owner_input::first_key_held("herdr_input_untouched");
        return Err(owned_hold("gate_refused"));
    }
    LEGACY_INPUT.result(run.run)?;
    Ok(true)
}

/// The rollout from `offset` until its turn ends, then the watcher handoff.
fn read_reply(
    turn: &CodexHerdrTurn<'_>,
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
    // Under settlement only the provider's terminal or the row pass's wake ends the read; the
    // tail asks whether the provider lives only of a final record that lacks its newline.
    let held =
        crate::services::provider::herdr_provider_terminal_only(turn.cancel.as_deref()).is_some();
    let read = crate::services::codex_tui::rollout_tail::tail_rollout_file_from_offset(
        path,
        offset,
        Some(&session_id),
        sender.clone(),
        turn.cancel.clone(),
        || {
            if held { !target.gone() } else { target.alive() }
        },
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
    use crate::services::provider::cancel_token_claude_interrupt::HERDR_SETTLEMENT_OVERRIDE;

    /// A follow-up's turn start, a stat of its rollout, is built only under settlement and then
    /// before its write; without settlement the write is all that runs.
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
            HERDR_SETTLEMENT_OVERRIDE.set(settled);
            let token = CancelToken::new();
            token.prepare_herdr_interrupt(ProviderKind::Codex, &owner);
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
        HERDR_SETTLEMENT_OVERRIDE.set(true);
        assert_eq!(seen, [vec!["write"], vec!["start", "write"]]);
    }
}

#[cfg(test)]
#[cfg(unix)]
mod coldstop_input_tests {
    use super::*;
    use crate::services::provider::herdr_before_start::InputPhase;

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
            let state = token.prepare_herdr_interrupt(ProviderKind::Codex, &owner);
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
                state.submission.lock().unwrap().phase,
                if untouched {
                    InputPhase::FinishedUntouched
                } else {
                    InputPhase::MayHaveWritten
                }
            );
        }
    }
}

#[cfg(test)]
mod composer_tests;
