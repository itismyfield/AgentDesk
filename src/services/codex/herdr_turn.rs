//! A Codex turn on a Herdr pane behind the default-off `runtime.herdr_codex_turn_enabled` switch:
//! one prompt to a launch's ready composer, its hold ending only once the hook Source is bound;

#[cfg(unix)]
pub mod busy;
mod first_input;
mod replacement;
pub use replacement::ChangedOptions;
use replacement::TurnSettings;
#[cfg(unix)]
pub mod restart_intent;
#[cfg(any(test, feature = "test-support"))]
pub use first_input::{pending_lookup_probe, submit_for_test, submit_owned_for_test};
use restart_intent::Previous;

use std::path::Path;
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
    HoldRelease, check_input_hold, composer, gate, hold_record, hold_resolve, launched, load,
    not_held, release_hold,
};
use crate::services::claude_tui::guarded_outcome::SubmissionError;
use crate::services::claude_tui::owner_input::Lineage;
use crate::services::codex_tui::host_input::{InputRun, PlanRun, legacy_result, run_herdr};
use crate::services::codex_tui::input::{
    PROMPT_READY_CANCELLED_ERROR, pane_looks_ready_for_codex_prompt,
    pane_shows_codex_interactive_modal, plan_prompt_submit, with_composer_mutation_lock,
};
use crate::services::codex_tui::warm_followup::evidence;
use crate::services::discord::session_transition::UnplacedLease;
use crate::services::herdr_launch::{
    HerdrLaunch, HerdrLaunchCommand, HerdrLaunchEndpoint, HerdrLaunchHost, OwnerPort, clear_epoch,
    launch_herdr_session,
    unplaced::{self, Resolution, Unplaced},
};
use crate::services::provider::cancel_token_claude_interrupt::{
    HerdrSubmission, HerdrTurnStart, herdr_stop_settlement_available,
};
use crate::services::provider::{
    CancelToken, ProviderKind, ReadOutputResult, cancel_requested, is_readonly_tool_policy,
};
use crate::services::session_host::HerdrTarget;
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
    pub goals: Option<bool>,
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
        target: &HerdrTarget,
    ) -> Result<bool, String>;
    /// `Ok` only while the reconcile reads the Bound execution as a match.
    fn confirm_bound(
        &self,
        owner: &HostedOwner,
        record: &HostedExecution,
        target: &HerdrTarget,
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
    child: Option<crate::services::herdr_launch::ChildLaunchPlan>,
    ports: &dyn CodexHerdrPorts,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    if let Some(plan) = &child {
        plan.check(&turn.owner, &turn.endpoint)?;
        if !plan.admits(turn.row.unwrap_or(&HostedRecord::Legacy)) {
            return Err("child predecessor changed".into());
        }
    }
    let runtime = Handle::try_current().map_err(|error| format!("herdr turn: {error}"))?;
    let _launching = clear_epoch::Launching::enter(&turn.owner)?;
    #[cfg(unix)]
    let attempt = crate::services::codex_tui::execution_end::attempt::begin(
        Some(turn.channel_id),
        Some(&turn.owner.logical_key),
    );
    // The turn takes its stop state before launch, so a stop is recorded whatever the switch says;
    // a stop that cancelled it first, or another turn's state, leaves it to write nothing.
    if (herdr_stop_settlement_available()
        || crate::services::tui_o::exact_submission::logical_key().is_some())
        && let Some(token) = turn.cancel.as_deref()
        && token
            .try_prepare_herdr_interrupt(ProviderKind::Codex, &turn.owner)
            .is_none()
    {
        return Err(
            match token.cancelled.load(std::sync::atomic::Ordering::Acquire) {
                true => PROMPT_READY_CANCELLED_ERROR.to_string(),
                false => "herdr turn: the token holds another turn's stop state".to_string(),
            },
        );
    }
    if crate::services::provider::herdr_before_start::prelaunch_closed(turn.cancel.as_deref())? {
        return Ok(());
    }
    let result = (|| {
        let settings = TurnSettings::new(&turn);
        let (nonce, lineage) = match turn.row {
            Some(HostedRecord::Known(record)) if record.state == HostedState::Bound => {
                check_input_hold(&turn.owner, record, delivered)?;
                let target = gate(record)?;
                ports.confirm_bound(&turn.owner, record, &target)?;
                let plan = plan_prompt_submit(turn.prompt)?;
                let Some(previous) = settings.replacement(record)? else {
                    drop(settings);
                    attempt.finish_spawn();
                    return followup(&turn, &target, record, plan, sender);
                };
                let nonce = fresh_launch(&turn, &runtime, ports, settings, Some(previous), None)?;
                let previous_nonce = record.execution_nonce.clone();
                (nonce, Lineage::Replaced { previous_nonce })
            }
            Some(HostedRecord::Known(record)) if record.state == HostedState::Pending => {
                check_input_hold(&turn.owner, record, delivered)?;
                settings.kept(&record.execution_nonce)?;
                let nonce = pending_launch(&turn, &runtime, ports, record, settings)?;
                (nonce, Lineage::Pending)
            }
            Some(HostedRecord::Unknown(_)) => {
                return Err("herdr turn: unreadable hosted record".into());
            }
            _ => (
                fresh_launch(&turn, &runtime, ports, settings, None, child)?,
                Lineage::Created,
            ),
        };
        #[cfg(unix)]
        attempt.finish_spawn();
        first_prompt(&turn, &runtime, ports, &nonce, lineage, sender)
    })();
    let failed = result.is_err();
    crate::services::provider::herdr_before_start::finish_execution(turn.cancel.as_deref(), failed);
    result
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
            turn.goals,
            turn.working_dir,
        )
}

fn launch_of(
    turn: &CodexHerdrTurn<'_>,
    home: Option<&Path>,
    ports: &dyn CodexHerdrPorts,
) -> Result<(HerdrLaunch, Option<Previous>), String> {
    use restart_intent::StartIntent;
    let provider_root = home.map(|home| home.join("sessions"));
    let start = match provider_root.as_deref() {
        Some(root) => restart_intent::resume_of(turn, || ports.effort_resume(), root)?,
        None => StartIntent::Fresh,
    };
    let (resume, previous) = match start {
        StartIntent::Fresh => (None, None),
        StartIntent::Resume(id, start) => (Some((id, start)), None),
        StartIntent::Fallback(previous) => (None, Some(previous)),
    };
    let (native, resume_start) = resume.unzip();
    Ok((
        HerdrLaunch {
            child: None,
            endpoint: Some(turn.endpoint.clone()),
            owner: turn.owner.clone(),
            channel_id: Some(turn.channel_id),
            expected_native_session_id: native,
            resume: resume_start.is_some(),
            provider_root,
            resume_start,
        },
        previous,
    ))
}

/// A new execution; hooks and daemon isolation are judged before its Pending row is written.
fn fresh_launch(
    turn: &CodexHerdrTurn<'_>,
    runtime: &Handle,
    ports: &dyn CodexHerdrPorts,
    settings: TurnSettings<'_>,
    previous: Option<replacement::Replacement<'_>>,
    child: Option<crate::services::herdr_launch::ChildLaunchPlan>,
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
    let host = ports.launch_host().ok_or("herdr turn: no launch host")?;
    let logical = &turn.owner.logical_key;
    let overlay = crate::services::discord::org_schema::overlay_from_tmux_session(
        ProviderKind::Codex,
        logical,
    )?;
    let home = codex_herdr_home(&overlay).ok_or("codex herdr launch: no Codex home")?;
    let replacing = previous.is_some();
    let _lease = previous
        .map(|previous| replacement::retire(turn, runtime, ports, previous, &home))
        .transpose()?;
    let mut plan = crate::services::turn_host::HerdrTurnPlan {
        endpoint: turn.endpoint.clone(),
        row: None,
        bootstrap: turn.bootstrap,
    };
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
        plan.row = Some(row);
    }
    let child = if needs_child {
        let key = plan.row.as_ref().and_then(|row| row.session_key());
        Some(
            plan.codex_child(turn.channel_id, key, &turn.owner)?
                .ok_or("child launch requires parent authority")?,
        )
    } else {
        child
    };
    let turn = &CodexHerdrTurn {
        row: plan.row.as_ref().map(|row| &row.record).or(turn.row),
        ..turn.clone()
    };
    let prepare = |prepared: &PreparedIncarnation, observed: Option<&HostedRecord>, previous| {
        if turn.bootstrap {
            crate::services::tui_prompt_dedupe::clear_relaunch::herdr_bootstrap::vacant_recheck(
                logical,
            )?;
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
        && let Some(observed) = &plan.row
        && let Some(operator) = runtime
            .block_on(resume_plan::load_operator_target_pg(turn.pool, observed))
            .map_err(|error| error.to_string())?
    {
        if child.is_some() {
            return Err("operator resume cannot create a fresh child".into());
        }
        use crate::services::herdr_launch::{ResumePreparation, launch_with_preparation};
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
        return launched(runtime.block_on(launch_with_preparation(
            turn.pool,
            launch,
            |prepared| prepare(prepared, None, None),
            host,
            Some(preparation),
        )));
    }
    let (mut launch, fallback) = launch_of(turn, Some(&home), ports)?;
    launch.child = child;
    launched(
        runtime.block_on(crate::services::herdr_launch::launch_from_predecessor(
            turn.pool,
            launch,
            |incarnation, observed| {
                if incarnation.context.resume_start.is_some() && turn.row != Some(observed) {
                    return Err("Codex restart predecessor changed".into());
                }
                prepare(incarnation, Some(observed), fallback)
            },
            host,
        )),
    )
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
        && let Some(instructions) = token.fallback_instructions(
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
        Some(&context.execution_nonce),
    )?;
    Ok(command)
}

/// A Pending execution whose first prompt never reached its composer: no hook of it is logged and
/// no hold is left. A pane without evidence is only probed again, never created.
fn pending_launch(
    turn: &CodexHerdrTurn<'_>,
    runtime: &Handle,
    ports: &dyn CodexHerdrPorts,
    record: &HostedExecution,
    settings: TurnSettings<'_>,
) -> Result<String, String> {
    let nonce = &record.execution_nonce;
    if hook_logged(turn, nonce)? {
        return Err(format!(
            "herdr turn: pending codex execution {nonce} already took its first prompt"
        ));
    }
    if record.location.is_none() && record.expected.is_none() {
        let target = Unplaced {
            pool: turn.pool,
            owner: &turn.owner,
            nonce,
            endpoint: &turn.endpoint,
            host: ports.launch_host().ok_or("herdr turn: no launch host")?,
            quiet: unplaced::quiet(),
            close_unrecorded: ports.owner_port().close_unrecorded,
        };
        let lease = ports.unplaced_lease(&turn.owner);
        return match unplaced::resolve_for_turn(runtime, lease, target)? {
            Resolution::Retired => fresh_launch(turn, runtime, ports, settings, None, None),
            _ => Ok(nonce.clone()),
        };
    }
    if record.expected.is_none() {
        let host = ports.launch_host().ok_or("herdr turn: no launch host")?;
        let never = |_: &PreparedIncarnation| -> Result<HerdrLaunchCommand, String> {
            Err("a pending pane is never created again".into())
        };
        let (launch, _) = launch_of(turn, None, ports)?;
        launched(runtime.block_on(launch_herdr_session(turn.pool, launch, never, host)))?;
    }
    Ok(nonce.clone())
}

/// Whether any hook of execution `nonce` reached the pane's log; Codex sends its first hook only
/// with the first prompt. An unreadable log counts as one.
fn hook_logged(turn: &CodexHerdrTurn<'_>, nonce: &str) -> Result<bool, String> {
    let events = binding_events_since(turn.channel_id, 0)
        .map_err(|error| format!("herdr turn: binding log unreadable: {error}"))?;
    let logical = turn.owner.logical_key.as_str();
    Ok(events.iter().any(|event| {
        event.tmux_session == logical && event.execution_nonce.as_deref() == Some(nonce)
    }))
}

/// The source execution `nonce`'s own startup/resume hook recorded, while it is the pane's
/// latest record; refusal audits do not move the pane.
fn logged_source(turn: &CodexHerdrTurn<'_>, nonce: &str) -> Option<SourceId> {
    execution_source(turn.channel_id, &turn.owner.logical_key, nonce)
}

fn hold_source(record: &hold_record::HoldRecord) -> Option<(SourceId, u64)> {
    use crate::services::tui_prompt_dedupe::{binding_context, binding_events::codex::settled};

    let nonce = &record.execution_nonce;
    let context = binding_context::execution_context("codex", nonce).ok()?;
    if context.tmux_session != record.logical_key {
        return None;
    }
    let source = settled::read_herdr(context.channel_id?, &record.logical_key, nonce)
        .ok()??
        .source;
    let offset = binding_context::herdr_resume::start_offset(&context, &source).ok()?;
    Some((source, offset))
}

fn delivered(record: &hold_record::HoldRecord) -> bool {
    if record.provider != "codex" {
        return false;
    }
    let Some((source, start)) = hold_source(record) else {
        return false;
    };
    let file = Some((source.dev, source.ino));
    if !record.transcript.is_empty()
        && (Path::new(&record.transcript) != source.path || record.file != file)
    {
        return false;
    }
    let mut pinned = record.clone();
    pinned.transcript = source.path.display().to_string();
    pinned.file = file;
    pinned.offset_before = start.max(record.offset_before);
    hold_resolve::transcript_matches(&pinned, |line| {
        serde_json::from_str(line)
            .ok()
            .and_then(|row| crate::services::codex_tui::busy_inject::user_input(&row))
            .is_some_and(|(body, _)| {
                hold_record::sha256_hex(body.as_bytes()) == record.frame_sha256
            })
    })
}

fn record_hold(
    logical: &str,
    nonce: &str,
    prompt: &str,
    source: Option<(&Path, u64)>,
) -> Result<(), String> {
    let record = crate::services::claude::herdr_turn::first_input::input_record(
        "codex",
        logical,
        nonce,
        prompt,
        source,
        chrono::Utc::now(),
    );
    hold_record::write(&record).map(drop).inspect_err(|_| {
        if crate::services::claude_tui::owner_input::active() {
            crate::services::claude_tui::owner_input::vetoed("hold_unavailable");
        }
    })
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
    match runtime.block_on(load(turn.pool, &turn.owner)) {
        HostedLookup::Found(found) => match found.record {
            HostedRecord::Known(record) if record.execution_nonce == nonce => Ok(record),
            other => Err(format!("herdr turn: row moved on: {other:?}")),
        },
        other => Err(format!("herdr turn: row unreadable: {other:?}")),
    }
}

/// Polls the pane until Codex's composer is ready and returns that screen. A modal waits on a
/// person, so it stops the turn at once; a cancel or the deadline stops it too, nothing written.
fn composer_ready(
    target: &HerdrTarget,
    cancel: Option<&CancelToken>,
    wait: Duration,
) -> Result<String, String> {
    use std::ops::ControlFlow;
    composer::wait_for(cancel, wait, || match target.capture(-80) {
        Some(screen) if pane_looks_ready_for_codex_prompt(&screen) => {
            ControlFlow::Break(Ok(screen))
        }
        Some(screen) if pane_shows_codex_interactive_modal(&screen) => {
            ControlFlow::Break(Err("herdr turn: a codex modal holds the composer".into()))
        }
        _ => ControlFlow::Continue(()),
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

fn owned_hold(reason: &'static str) -> SubmissionError {
    crate::services::claude_tui::owner_input::vetoed(reason);
    SubmissionError::Legacy(format!("herdr turn: {reason}"))
}

fn owned_composer(
    target: &HerdrTarget,
    cancel: Option<&CancelToken>,
) -> Result<(), SubmissionError> {
    if cancel_requested(cancel) {
        return Err(owned_hold("cancelled"));
    }
    use crate::services::codex_tui::busy_inject::{Veto, admit};

    let capture = target
        .capture_ansi(-80)
        .ok_or_else(|| owned_hold("capture_unavailable"))?;
    admit(&capture, true).map_err(|veto| {
        owned_hold(if veto == Veto::Modal {
            "Modal"
        } else {
            "capture_unavailable"
        })
    })?;
    Ok(())
}

/// The launch of `turn`, for tests outside this module.
#[cfg(any(test, feature = "test-support"))]
pub fn launch_of_for_test(
    turn: &CodexHerdrTurn<'_>,
    provider_root: Option<&Path>,
    ports: &dyn CodexHerdrPorts,
    _owner_port: OwnerPort,
) -> Result<HerdrLaunch, String> {
    launch_of(turn, provider_root, ports).map(|(launch, _)| launch)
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
    let previous = match restart_intent::resume_of(turn, || Ok(None), &launch.2.join("sessions"))? {
        restart_intent::StartIntent::Fallback(previous) => Some(previous),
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
    evidence::write(logical, &options, Some(nonce))
}

/// The launch-options check of a later prompt, for tests outside this module.
#[cfg(any(test, feature = "test-support"))]
pub fn options_kept_for_test(turn: &CodexHerdrTurn<'_>, nonce: &str) -> Result<(), String> {
    TurnSettings::new(turn).kept(nonce)
}

/// Whether a run that submitted nothing left the composer as it was: only a refusal or a cancel
/// with no write attempted. An unclear send may have landed, whatever its flags say.
fn composer_untouched(run: &PlanRun) -> bool {
    matches!(run.run, InputRun::Refused(_) | InputRun::Cancelled { .. })
        && !run.enter_attempted
        && !run.composer_mutated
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
    first_input::submit_owned(turn, hook, lineage, record).map(drop)
}

/// A test's prepared Codex tmux argv create handed to the owner hook on this thread; it lives here
/// because the tmux launch module is private to Codex.
#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn owned_spawn_for_tests(
    context: &crate::services::tui_prompt_dedupe::binding_context::BindingContext,
    at: (&str, &str),
    prompt: &str,
    command: String,
) -> Result<std::process::Output, String> {
    let hook = crate::services::claude_tui::owner_input::launch_hook().ok_or("no owner hook")?;
    super::tui_session_launch::first_input::spawn_owned(hook, context, at, prompt, command)
}

/// The first prompt of execution `nonce`: one gated write on a ready composer, then its own hook
/// Source, the attach, the hold's end and the new rollout from its start.
fn first_prompt(
    turn: &CodexHerdrTurn<'_>,
    runtime: &Handle,
    ports: &dyn CodexHerdrPorts,
    nonce: &str,
    lineage: Lineage,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    let created = matches!(lineage, Lineage::Created | Lineage::Replaced { .. });
    let submitted = match crate::services::claude_tui::owner_input::launch_hook() {
        // The owner waiting on this thread writes the first prompt as its own effect.
        Some(hook) => {
            let record = current_record(turn, runtime, nonce)?;
            Some(first_input::submit_owned(turn, hook, lineage, &record)?)
        }
        None => first_input::submit(turn, runtime, nonce)?,
    };
    let Some(submitted) = submitted else {
        return Ok(());
    };
    first_input::observe(turn, runtime, ports, nonce, created, sender, submitted)
}

/// One gated write under the token's submission observation, as a stop delivery reads it; a
/// follow-up's turn start is built and recorded under the same lock, before its input, only then.
fn observed_input(
    cancel: Option<&CancelToken>,
    nonce: &str,
    start: impl FnOnce() -> Option<HerdrTurnStart>,
    write: impl FnOnce() -> PlanRun,
) -> Result<crate::services::provider::herdr_before_start::InputRun<PlanRun>, String> {
    use crate::services::provider::herdr_before_start::InputRun as HerdrInputRun;
    let state = cancel.filter(|_| {
        herdr_stop_settlement_available()
            || crate::services::tui_o::exact_submission::logical_key().is_some()
    });
    let Some(state) = state.and_then(CancelToken::herdr_interrupt_state) else {
        crate::services::tui_o::exact_submission::begin_input()?;
        let run = write();
        crate::services::tui_o::exact_submission::observe_untouched(composer_untouched(&run));
        return Ok(HerdrInputRun::Ran(run));
    };
    let mut submitted = state.submission.lock().unwrap_or_else(|e| e.into_inner());
    if !state.prepare_input(&mut submitted) {
        return Ok(HerdrInputRun::Closed);
    }
    submitted.execution = Some(nonce.to_owned());
    crate::services::tui_o::exact_submission::begin_input()?;
    if let Some(start) = start()
        && !state.record_turn_start(start)
    {
        return Err("herdr turn: the token already began another turn".into());
    }
    let run = write();
    crate::services::tui_o::exact_submission::observe_untouched(composer_untouched(&run));
    let observation = match &run.run {
        InputRun::Applied => HerdrSubmission::Submitted,
        InputRun::Indeterminate { .. } if run.enter_attempted => HerdrSubmission::Unknown,
        _ => HerdrSubmission::Unsubmitted,
    };
    state.finish_input(&mut submitted, observation, composer_untouched(&run));
    Ok(HerdrInputRun::Ran(run))
}

/// Records where this token's turn began, under settlement only; a second, different start refuses.
fn record_turn_start(cancel: Option<&CancelToken>, start: HerdrTurnStart) -> Result<(), String> {
    let state = cancel.filter(|_| {
        herdr_stop_settlement_available()
            || crate::services::tui_o::exact_submission::logical_key().is_some()
    });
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
fn followup(
    turn: &CodexHerdrTurn<'_>,
    target: &HerdrTarget,
    record: &HostedExecution,
    plan: Vec<crate::services::codex_tui::input::TuiInputAction>,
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
        composer_ready(target, turn.cancel.as_deref(), COMPOSER_READY_WAIT)?;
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
            let attempt = serde_json::json!({"host":"herdr","owner":logical,"root":socket,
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
            let cancel = turn.cancel.clone();
            let epoch_scope = clear_epoch::current();
            let submit = Box::new(move |frame: String| {
                let _epoch = clear_epoch::install(epoch_scope);
                let written = with_composer_mutation_lock(&logical, || {
                    owned_composer(&target, cancel.as_deref())?;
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
                        &logical,
                        &nonce,
                        cancel.as_deref(),
                        at,
                        &target,
                        &frame,
                        &plan,
                    )
                })?;
                match written {
                    true => Ok(()),
                    false => Err("herdr turn: the input closed before its first key"
                        .to_string()
                        .into()),
                }
            });
            let lineage = Lineage::Existing;
            hook(
                lineage,
                attempt,
                source,
                Some(format!("{socket}#{pane}")),
                submit,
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
                    logical,
                    nonce,
                    turn.cancel.as_deref(),
                    at,
                    target,
                    turn.prompt,
                    &plan,
                )
                .map_err(SubmissionError::into_legacy)
            })?;
            if !written {
                return Ok(());
            }
        }
    }
    let before = before.load(Ordering::SeqCst);
    read_reply(turn, target, &path, before, session_id, sender)
}

/// A bound execution's gated prompt under the token's observation; `false` when the input closed
/// before its first key.
fn followup_write(
    logical: &str,
    nonce: &str,
    cancel: Option<&CancelToken>,
    (path, before): (&std::path::Path, u64),
    target: &HerdrTarget,
    prompt: &str,
    plan: &[crate::services::codex_tui::input::TuiInputAction],
) -> Result<bool, SubmissionError> {
    let epoch_scope = clear_epoch::current();
    let checked = epoch_scope
        .as_ref()
        .map(|scope| scope.check_epoch())
        .transpose()
        .map_err(|_| owned_hold("clear_epoch_changed"))?;
    record_hold(logical, nonce, prompt, Some((path, before)))?;
    #[cfg(any(test, feature = "test-support"))]
    crate::services::provider::herdr_before_start::test_input_boundary(cancel);
    let start = || {
        let start = HerdrTurnStart::at_end_of(nonce, path, None);
        Some(HerdrTurnStart {
            offset: before,
            ..start
        })
    };
    let mut denied = false;
    let run = observed_input(cancel, nonce, start, || {
        let _permit = match checked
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
        run_herdr(target, plan, cancel)
    });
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
    if run.run == InputRun::Applied || composer_untouched(&run) {
        warn_release(logical, release_hold(nonce));
    }
    if crate::services::claude_tui::owner_input::active() && composer_untouched(&run) {
        crate::services::claude_tui::owner_input::first_key_held("herdr_input_untouched");
        return Err(owned_hold("gate_refused"));
    }
    legacy_result(run.run)?;
    Ok(true)
}

/// The rollout from `offset` until its turn ends, then the watcher handoff.
fn read_reply(
    turn: &CodexHerdrTurn<'_>,
    target: &HerdrTarget,
    path: &Path,
    offset: u64,
    session_id: String,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    let _ = sender.send(StreamMessage::Init {
        session_id: session_id.clone(),
        raw_session_id: Some(session_id.clone()),
    });
    // Under settlement only the provider's terminal or the row pass's wake ends the read; the
    // tail asks whether the provider lives only of a final record that lacks its newline.
    let held =
        crate::services::provider::herdr_provider_terminal_only(turn.cancel.as_deref()).is_some();
    let gone = || target.provider_absent() == Ok(true) && !target.execution_alive();
    let read = crate::services::codex_tui::rollout_tail::tail_rollout_file_from_offset(
        path,
        offset,
        Some(&session_id),
        sender.clone(),
        turn.cancel.clone(),
        || {
            if held {
                !gone()
            } else {
                target.execution_alive()
            }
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
                    cause: crate::services::codex_tui::host_input::StopCause::Send(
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
