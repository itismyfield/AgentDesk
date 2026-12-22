//! Forward launch preparation preserves the existing source/account and resume checks.
use super::super::fresh_notice::{Lost, announce_herdr};
use super::*;
use crate::db::dispatched_sessions::hosted_execution::resume_plan;
use crate::services::herdr_launch::{ResumePreparation, launch_with_preparation};
use crate::services::session_host::{self, HostKindMarker, read_host_kind_marker};
use crate::services::tui_o::shadow::capture::{FileMatch, file_identity, file_match, same_file};
use crate::services::tui_prompt_dedupe::{binding_context as context, binding_events as events};
use std::sync::OnceLock;

struct MissingWriterChecks {
    present: fn(u64) -> bool,
    admits: MissingWriterAdmits,
}

pub(crate) enum MissingWriterAdmission {
    Existing,
    UnboundSuccessor,
}

type MissingWriterAdmits = fn(u64, &str, &str, Option<&str>) -> Option<MissingWriterAdmission>;

static MISSING_WRITER_CHECKS: OnceLock<MissingWriterChecks> = OnceLock::new();

pub(crate) fn install_missing_writer_checks(present: fn(u64) -> bool, admits: MissingWriterAdmits) {
    let _ = MISSING_WRITER_CHECKS.set(MissingWriterChecks { present, admits });
}

pub(crate) fn missing_writer_admits(channel: u64, logical: &str, nonce: &str) -> bool {
    missing_writer_admission(channel, logical, nonce, None).is_some()
}

pub(crate) fn missing_writer_admits_unplaced(channel: u64, logical: &str, nonce: &str) -> bool {
    matches!(
        missing_writer_admission(channel, logical, nonce, None),
        Some(MissingWriterAdmission::UnboundSuccessor)
    )
}

fn missing_writer_admission(
    channel: u64,
    logical: &str,
    nonce: &str,
    installing: Option<&str>,
) -> Option<MissingWriterAdmission> {
    MISSING_WRITER_CHECKS
        .get()
        .and_then(|checks| (checks.admits)(channel, logical, nonce, installing))
}

#[derive(Default)]
struct Selection {
    session: Option<String>,
    retired: bool,
    binding: Option<BindingEvent>,
    // The original pin and the observed file differ only by device after a verified reboot.
    target: Option<Approval>,
    renumbered: Option<events::SourceId>,
    replaced: Option<String>,
    missing: Option<events::SourceId>,
}

struct Approval {
    source: events::SourceId,
    pin: BindingEvent,
    prior_end: &'static str,
    reboot_handoff: bool,
}

/// Preserve the wrapper's scheduling-refusal prefix while adding stages to launch errors.
fn launch_error(stage: &str, error: String) -> String {
    if error.starts_with("NotSent(") {
        error
    } else {
        format!("herdr launch {stage}: {error}")
    }
}

mod resume;
use crate::services::claude_tui::transcript_tail::previous_transcript_path;
use resume::{Decision, operator_claude_cwd};

impl Decision {
    fn after_dead_resume(
        turn: &HerdrTurn<'_>,
        runtime: &Handle,
        overlay: &ProviderAuthOverlay,
        row: i64,
        switched: Option<&str>,
    ) -> Self {
        use crate::services::tmux_common::{claude_session_auth, claude_session_auth_matches};
        let logical = &turn.owner.logical_key;
        let pinned = events::pinned_source_at(turn.channel_id, logical);
        let pin = pinned.as_ref().ok().and_then(Option::as_ref);
        let Some(session) = switched
            .or_else(|| pin.map(|(source, _)| source.session_id.as_str()))
            .or(turn.session_id)
        else {
            return Self::default();
        };
        let path = || {
            if pinned.is_err() {
                return None;
            }
            if !claude_session_auth_matches(logical, session, &overlay.profile_id).ok()? {
                if switched.is_some() || !claude_session_auth(logical, "").ok()??.is_empty() {
                    return None;
                }
                let (source, at) = pin?;
                let binding = latest_logged(turn.channel_id, logical)?;
                let target = runtime
                    .block_on(resume_plan::load_target_pg(turn.pool, row))
                    .ok()??;
                if binding.channel_id != turn.channel_id
                    || binding.provider != "claude"
                    || target["owner"] != serde_json::json!(turn.owner)
                    || target["profile"] != overlay.profile_id
                    || target["provider_root"] != operator_claude_root(overlay)?.to_str()?
                    || target["binding_nonce"] != binding.execution_nonce.as_deref()?
                    || target["binding_version"] != binding.seq
                    || target["source"] != serde_json::json!(source)
                    || target["pinned_at"] != serde_json::json!(at)
                {
                    return None;
                }
            }
            let source = session_handoff::transcript_file(
                Path::new(turn.working_dir),
                session,
                overlay.home.as_deref(),
            )
            .ok()??;
            let path = previous_transcript_path(
                &source,
                || operator_claude_root(overlay),
                pin.map(|(file, _)| file),
            )?;
            let (file, at) = pin.map_or((&source, None), |(file, at)| (file, *at));
            (verified_file(file, at).ok()?.as_ref() == Some(&source)).then_some(path)
        };
        Self::lost(session, path())
    }

    fn instructions<'a>(&self, turn: &HerdrTurn<'a>) -> Option<std::borrow::Cow<'a, str>> {
        let system = turn.system_prompt;
        turn.cancel
            .as_ref()
            .and_then(|token| {
                token.claude_fallback_instructions(system, turn.channel_id, self.previous()?)
            })
            .map(std::borrow::Cow::Owned)
            .or_else(|| system.map(std::borrow::Cow::Borrowed))
    }
}

fn resumed_session(
    turn: &HerdrTurn<'_>,
    runtime: &Handle,
    overlay: &ProviderAuthOverlay,
    selected: &Selection,
) -> Result<Decision, String> {
    let target = (turn.pool, turn.channel_id);
    let lost = |id: &str, why: Lost<'_>| {
        announce_herdr(runtime, target, id, why);
        Decision::lost(id, None)
    };
    if let Some(source) = &selected.missing {
        return Ok(lost(&source.session_id, Lost::Missing(&source.path)));
    }
    let Some(session) = selected.session.as_deref() else {
        return Ok(selected
            .replaced
            .as_deref()
            .map(|id| lost(id, Lost::Replaced))
            .unwrap_or_default());
    };
    let logical = &turn.owner.logical_key;
    let profile = &overlay.profile_id;
    if !crate::services::tmux_common::claude_session_auth_matches(logical, session, profile)? {
        return Ok(lost(session, Lost::OtherAccount));
    }
    let working_dir = Path::new(turn.working_dir);
    let home = overlay.home.as_deref();
    let source = session_handoff::transcript_file(working_dir, session, home)?;
    let Some(source) = resume::approved_source(source, selected.renumbered.as_ref())? else {
        let missing = claude_transcript_path(working_dir, session, home)?;
        return Ok(lost(session, Lost::Missing(&missing)));
    };
    let Some(offset) = session_handoff::resume_offset(turn.channel_id, &source)? else {
        announce_herdr(runtime, target, session, Lost::Unresumable);
        let pin = selected.target.as_ref().map(|target| &target.source);
        let path = previous_transcript_path(&source, || operator_claude_root(overlay), pin);
        return Ok(Decision::lost(session, path));
    };
    Decision::verified(source, offset)
}

pub fn operator_claude_root(overlay: &ProviderAuthOverlay) -> Option<PathBuf> {
    overlay
        .home
        .as_ref()
        .map(|path| path.join("projects"))
        .or_else(crate::services::claude_tui::hook_output_guard::configured_claude_projects_root)
}

pub fn operator_claude_source(
    target: &resume_plan::OperatorTarget,
) -> Result<events::SourceId, String> {
    let source = session_handoff::transcript_file(
        Path::new(&target.cwd),
        &target.source.session_id,
        target.provider_root.parent(),
    )?
    .ok_or("Claude operator resume transcript is absent")?;
    let proof = &target.source;
    let channel = target
        .owner
        .channel_id
        .parse::<u64>()
        .map_err(|e| e.to_string())?;
    let root = Path::new(&target.owner.runtime_root);
    let store = crate::services::tui_o::store::OStore::existing(root)
        .ok_or("Claude operator resume has no O store")?;
    let cursors = store
        .peek_cursors(channel)
        .map_err(|error| format!("{error:?}"))?;
    if source.path != proof.path
        || (source.dev, source.ino) != (proof.dev, proof.ino)
        || verified_file(&source, None)?.as_ref() != Some(&source)
        || !operator_claude_cwd(&source, Path::new(&target.cwd))
            .map_err(|error| error.to_string())?
        || cursors
            .iter()
            .filter(|cursor| cursor.source == source)
            .count()
            != 1
        || !session_handoff::o_reads(channel, &source)?
    {
        return Err("Claude operator resume has no exact transcript and O cursor".into());
    }
    Ok(source)
}

fn select_operator(
    turn: &HerdrTurn<'_>,
    overlay: &ProviderAuthOverlay,
    target: &resume_plan::OperatorTarget,
) -> Result<(Selection, Option<events::SourceId>), String> {
    let root = operator_claude_root(overlay);
    if target.owner != turn.owner
        || overlay.profile_id != target.profile
        || root.as_ref() != Some(&target.provider_root)
        || Path::new(turn.working_dir).canonicalize().ok().as_deref()
            != Some(Path::new(&target.cwd))
        || turn.force_fresh
    {
        return Err("Claude operator resume target does not match the launch".into());
    }
    let source = operator_claude_source(target)?;
    let records = crate::services::herdr_launch::operator_resume_records(
        turn.channel_id,
        &turn.owner.runtime_root,
    )?;
    let pin = records.iter().find(|event| {
        event.seq == target.source.binding_seq && event.tmux_session == turn.owner.logical_key
            && event.channel_id == turn.channel_id && event.provider == "claude"
            && event.execution_nonce.as_deref() == Some(&target.source.binding_nonce)
            && matches!(&event.new, BindingTarget::Source(seen) | BindingTarget::Resolved {source: seen, ..}
                        if *seen == source)
    }).ok_or("Claude operator resume binding no longer matches")?;
    Ok((
        Selection {
            session: Some(source.session_id.clone()),
            retired: true,
            binding: bound_event(&records, &turn.owner.logical_key).cloned(),
            target: Some(Approval {
                source: source.clone(),
                pin: pin.clone(),
                prior_end: "operator_retired",
                reboot_handoff: false,
            }),
            renumbered: None,
            replaced: None,
            missing: None,
        },
        Some(source),
    ))
}

/// The launch and attach of a turn's source, for tests outside this module.
#[cfg(any(test, feature = "test-support"))]
pub fn launched_source_for_test(
    turn: &HerdrTurn<'_>,
    runtime: &Handle,
    ports: &dyn HerdrTurnPorts,
) -> Result<Attached, String> {
    launched_source(turn, runtime, ports)
}

/// A new execution: create, evidence, SessionStart, then attach; no prompt before the attach.
/// A resume closes only its verified old pane, then reads the latest native binding again.
pub(super) fn launched_source(
    turn: &HerdrTurn<'_>,
    runtime: &Handle,
    ports: &dyn HerdrTurnPorts,
) -> Result<Attached, String> {
    launch_planned(turn, runtime, ports, None)
}

pub(super) fn launch_planned(
    turn: &HerdrTurn<'_>,
    runtime: &Handle,
    ports: &dyn HerdrTurnPorts,
    child: Option<(
        crate::services::herdr_launch::ChildLaunchPlan,
        Option<(u64, u64)>,
    )>,
) -> Result<Attached, String> {
    use crate::db::dispatched_sessions::provider_resume_fence;
    let deadline = chrono::Utc::now() + chrono::TimeDelta::seconds(180);
    let host = ports.launch_host().ok_or("herdr turn: no launch host")?;
    let working_dir = Path::new(turn.working_dir);
    let hook_endpoint = turn
        .hook_endpoint
        .clone()
        .ok_or("herdr turn: no hook endpoint")?;
    let logical = &turn.owner.logical_key;
    let overlay = ports
        .auth_overlay(logical)
        .map_err(|e| launch_error("auth_overlay", e))?;
    let auth = crate::services::provider_auth_profile::overlay_shell_env_lines(&overlay)
        .map_err(|e| launch_error("auth_overlay", e))?;
    let (child, original) = match child {
        Some((child, original)) => (Some(child), original),
        None => (
            None,
            crate::services::claude_tui::owner_input::original_identity(),
        ),
    };
    let (clear_generation, fence, observed, plan, operator) = runtime
        .block_on(async {
            let generation = resume_plan::clear_generation_pg(turn.pool, &turn.owner)
                .await
                .map_err(|e| e.to_string())?;
            let fence = provider_resume_fence::load_for_owner_pg(turn.pool, &turn.owner).await?;
            let row = match load(turn.pool, &turn.owner).await {
                HostedLookup::Found(row) => row,
                other => return Err(format!("{other:?}")),
            };
            let plan = match original {
                Some(original) => resume_plan::load_plan_pg(turn.pool, row.session_id(), original)
                    .await
                    .map_err(|e| e.to_string())?,
                None => None,
            };
            let operator = resume_plan::load_operator_target_pg(turn.pool, &row)
                .await
                .map_err(|error| error.to_string())?;
            Ok((generation, fence, row, plan, operator))
        })
        .map_err(|e| launch_error("resume_fence", e))?;
    let channel = turn.channel_id;
    if let Some(child) = &child {
        child.check(&turn.owner, &turn.endpoint)?;
        if operator.is_some() || !child.admits(&observed.record) {
            return Err(
                "fresh child launch predecessor changed or operator resume selected".into(),
            );
        }
    }
    let parked = if MISSING_WRITER_CHECKS
        .get()
        .is_some_and(|checks| (checks.present)(channel))
    {
        let Some(HostedRecord::Known(prior)) = turn.row else {
            return Err("herdr launch: missing writer has no retired execution".into());
        };
        if prior.state != HostedState::Retired
            || prior.owner != turn.owner
            || !matches!(&observed.record, HostedRecord::Known(current) if current == prior)
            || !missing_writer_admits(channel, logical, &prior.execution_nonce)
        {
            return Err("herdr launch: missing writer claim changed".into());
        }
        Some(prior.execution_nonce.clone())
    } else {
        None
    };
    let mut earlier = child.is_none().then(|| ports.earlier_tmux(logical));
    let spent = super::dead_resume::spent(turn, &observed.record);
    let stale = super::dead_resume::fresh(turn, &observed.record, plan.as_ref(), spent.as_ref());
    let switched = spent.as_ref().filter(|_| {
        stale
            && plan
                .as_ref()
                .is_some_and(|plan| plan["next_mode"] == "resume")
    });
    if let Some(spent) = switched {
        let target = (turn.pool, turn.channel_id);
        announce_herdr(runtime, target, &spent.session, Lost::Unresumable);
    }
    let select = |earlier: &mut dyn EarlierExecution| {
        let mut prior = PriorExecution {
            earlier,
            owner: &turn.owner,
            row: Some(&observed.record),
        };
        select_session(turn.channel_id, logical, turn.session_id, &mut prior)
            .map_err(|e| launch_error("current_session", e))
    };
    let (selected, decision) = if let Some(operator) = &operator {
        if parked.is_some() {
            return Err(launch_error(
                "operator_resume",
                "missing writer requires a fresh successor".into(),
            ));
        }
        let (selection, resumed) = select_operator(turn, &overlay, &operator.target)
            .map_err(|error| launch_error("operator_resume", error))?;
        (selection, Decision::resume(resumed))
    } else if child.is_some() || turn.force_fresh || fence.is_some() {
        Default::default()
    } else if stale {
        let prior = switched.map(|spent| spent.session.as_str());
        let row = observed.session_id();
        let lost = Decision::after_dead_resume(turn, runtime, &overlay, row, prior);
        (Selection::default(), lost)
    } else {
        let earlier = earlier.as_mut().ok_or("unexpected child handoff")?;
        let first = select(earlier.as_mut())?;
        let prior = if first.missing.is_some() {
            None
        } else {
            resumed_session(turn, runtime, &overlay, &first)
                .map_err(|e| launch_error("resume_source", e))?
                .source
        };
        if prior.is_some()
            && !first.retired
            && earlier.liveness() != session_handoff::Liveness::Ended
        {
            runtime
                .block_on(session_handoff::pinned_tmux::end(
                    "claude",
                    logical,
                    turn.channel_id,
                    None,
                    |_, _| async { Ok(!cancel_requested(turn.cancel.as_deref())) },
                ))
                .map_err(|e| launch_error("close_legacy", e))?;
        }
        let selected = select(earlier.as_mut())?;
        let resumed = resumed_session(turn, runtime, &overlay, &selected)
            .map_err(|e| launch_error("resume_source", e))?;
        (selected, resumed)
    };
    let resumed = decision.source.clone();
    let home = overlay.home.as_deref();
    let session_id = if let Some(source) = &resumed {
        source.session_id.clone()
    } else {
        super::super::fresh_claude_tui_session_resolution(working_dir, home)
            .map_err(|e| launch_error("fresh_session", e))?
            .session_id
    };
    let prepare = |prepared: &PreparedIncarnation| {
        // A greeting's own execution is known before its Pending row or pane can exist.
        crate::services::claude_tui::owner_input::record_successor(
            &prepared.context.execution_nonce,
        )
        .map_err(|e| launch_error("prepare_command", e))?;
        super::super::tui_session_launch::prepare_claude_herdr_launch(
            prepared,
            working_dir,
            (&session_id, resumed.as_ref()),
            decision.instructions(turn).as_deref(),
            (turn.model, turn.effort),
            hook_endpoint,
            (&auth, home),
        )
        .map_err(|e| launch_error("prepare_command", e))
    };
    let mut launch = launch(
        turn,
        Some(session_id.clone()),
        resumed.is_some(),
        ports.owner_port(),
    );
    launch.provider_root = operator_claude_root(&overlay);
    let target = match resumed.as_ref().zip(selected.target) {
        Some((actual, approval)) => {
            let pin = approval.source;
            let binding = approval.pin;
            if !same_file(actual, &pin)
                || (file_match(&pin, (actual.dev, actual.ino)) == FileMatch::Renumbered)
                    != approval.reboot_handoff
            {
                return Err(
                    "herdr launch: resume transcript differs from the approved target".into(),
                );
            }
            Some(serde_json::json!({
                    "source": pin, "pinned_at": binding.committed_at, "binding_nonce": binding.execution_nonce, "binding_version": binding.seq,
                    "prior_end": approval.prior_end, "reboot_handoff": approval.reboot_handoff, "owner": turn.owner,
                    "profile": overlay.profile_id, "provider_root": launch.provider_root,
            }))
        }
        None => None,
    };
    let marker = context::observe_spawn_nonce_marker(logical);
    let log = events::log_path(turn.channel_id).map_err(|e| e.to_string())?;
    let binding = selected.binding;
    let pin = binding.as_ref().map(|event| serde_json::json!({
        "binding_version": event.seq, "pinned_at": event.committed_at, "binding_nonce": event.execution_nonce,
    }));
    let owner = logical.clone();
    let source = resumed.clone();
    let missing = selected.missing;
    let approved = target.is_some();
    let profile = overlay.profile_id.clone();
    let attached_target = operator.as_ref().map(|pin| pin.target.clone());
    let operator_approved = attached_target.is_some();
    let recheck = move |nonce: Option<&str>| {
        session_host::with_tmux_source_authority(&owner, |_| {
            let current = context::observe_spawn_nonce_marker(&owner);
            let owns_marker = nonce.map_or(current == marker, |nonce| matches!(current, context::SpawnNonceMarker::Known(current) if current == nonce));
            let binding_current = || {
                log.as_ref().map_or(binding.is_none(), |path| {
                    matches!(events::records_strict_at(path), Ok(Ok(records))
                    if bound_event(&records, &owner) == binding.as_ref())
                })
            };
            owns_marker
                && parked.as_ref().is_none_or(|prior| {
                    missing_writer_admission(channel, &owner, prior, nonce).is_some()
                })
                && missing.as_ref().is_none_or(|lost| {
                    std::fs::metadata(&lost.path)
                        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                        && binding_current()
                })
                && match &source {
                    None => {
                        nonce.is_none()
                            || crate::services::tmux_common::write_claude_session_auth(
                                &owner, "", "",
                            )
                            .is_ok()
                    }
                    Some(file) => {
                        events::codex::source_file_matches(file)
                            && (!approved || verified_file(file, None).ok().flatten().is_some())
                            && (operator_approved
                                || crate::services::tmux_common::claude_session_auth_matches(
                                    &owner,
                                    &file.session_id,
                                    &profile,
                                ) == Ok(true))
                            && binding_current()
                    }
                }
        })
    };
    launch.child = child;
    let preparation = ResumePreparation {
        observed,
        recheck: Box::new(recheck),
        plan: resume_plan::Preparation {
            clear_generation,
            clear_token: fence.as_ref().map(|fence| fence.token),
            deadline,
            target,
            pin,
            original,
            profile: overlay.profile_id.clone(),
            spent: spent.as_ref().map(|spent| spent.nonce.clone()),
            operator,
        },
    };
    // Subscribe before the create so SessionStart cannot pass unseen.
    let mut hooks = ports.hook_events();
    let launch = launch_with_preparation(turn.pool, launch, prepare, host, Some(preparation));
    let outcome = runtime.block_on(launch);
    if let Ok(HerdrLaunchOutcome::Launched {
        execution_nonce,
        evidence: Err(EvidenceGap::NoneYet),
        ..
    }) = &outcome
    {
        return Err(retry_probe::refused(
            turn,
            &session_id,
            crate::domain::retry_wait::RetryCause::PendingUnproven {
                nonce: execution_nonce.clone(),
            },
            "herdr launch recorded its pane but has no provider evidence yet",
        ));
    }
    let nonce = launched(outcome).map_err(|e| launch_error("admit_create_evidence", e))?;
    let mut exited = super::dead_resume::watch(turn, runtime, ports, &nonce);
    session_started(
        turn,
        runtime,
        &mut hooks,
        (&session_id, &nonce, resumed.is_some()),
        &mut exited,
    )
    .map_err(|e| launch_error("session_start", e))?;
    if !operator_approved && let Some(captured) = fence {
        runtime
            .block_on(provider_resume_fence::release_pg(
                turn.pool,
                &captured,
                &session_id,
            ))
            .map_err(|error| launch_error("release_resume_fence", error))?;
    }
    if let Some(target) = attached_target {
        operator_claude_source(&target)
            .map_err(|error| launch_error("operator_resume_confirm", error))?;
    }
    let mut attached = attach(
        turn,
        runtime,
        ports,
        &nonce,
        (&session_id, resumed.is_some()),
    )
    .map_err(|e| launch_error("attach", e))?;
    if operator_approved && !attached.bound {
        attached.bound =
            runtime.block_on(bind_once_logged(turn, &nonce, attached.child.as_deref()));
        if !attached.bound {
            return Err(launch_error(
                "operator_resume_confirm",
                "selection was superseded".into(),
            ));
        }
    }
    Ok(attached)
}

fn bound_event<'a>(records: &'a [BindingEvent], logical: &str) -> Option<&'a BindingEvent> {
    records
        .iter()
        .rfind(|record| record.tmux_session == logical && record.provider == "claude")
}

fn select_session(
    channel: u64,
    logical: &str,
    original: Option<&str>,
    prior: &mut PriorExecution<'_>,
) -> Result<Selection, String> {
    let read = || {
        events::records_strict(channel)
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("handoff binding log corrupt: {e:?}"))
    };
    let mut records = read()?;
    let fallback = |binding| Selection {
        session: original.map(str::to_string),
        binding,
        ..Default::default()
    };
    let Some(latest) = bound_event(&records, logical) else {
        return Ok(fallback(None));
    };
    // A record without a nonce does not reset the writer's execution fold.
    let nonce = latest.execution_nonce.as_deref().or_else(|| {
        records
            .iter()
            .rev()
            .filter(|record| record.tmux_session == logical && record.provider == "claude")
            .find_map(|record| record.execution_nonce.as_deref())
    });
    let (pin, history) =
        events::claude_history_at(channel, logical, nonce).map_err(|e| e.to_string())?;
    if history.awaiting.is_some() {
        if let (Some(nonce), Some((missing, _))) = (nonce, pin)
            && prior.retired(nonce)
            && missing_writer_admits(channel, logical, nonce)
        {
            return Ok(Selection {
                binding: Some(latest.clone()),
                missing: Some(missing),
                ..Selection::default()
            });
        }
        return Err("handoff native session is still Pending".into());
    }
    let needs_pin = pin.is_none();
    let pin = match pin {
        Some(pin) => Some(pin),
        None => pin_retired_resume(channel, logical, latest, prior)?,
    };
    let legacy = pin.is_none();
    let (source, pinned_at) = pin
        .or_else(|| match &latest.new {
            events::BindingTarget::Source(source)
            | events::BindingTarget::Resolved { source, .. }
                if latest.evidence.hook_event.is_none() =>
            {
                Some((source.clone(), Some(latest.committed_at)))
            }
            _ => None,
        })
        .ok_or("handoff native session has no verified durable binding")?;
    if legacy {
        use crate::services::tui_prompt_dedupe::binding_context::{
            SpawnNonceMarker, observe_spawn_nonce_marker,
        };
        // A failed create can leave a marker without logging a native execution. A tmux resume
        // of the same transcript logs nothing either, so its marker is no live owner once it ended.
        match (nonce, observe_spawn_nonce_marker(logical)) {
            (Some(recorded), SpawnNonceMarker::Known(current))
                if recorded != current
                    && !ended_tmux_execution(logical, prior.earlier, false)
                    && !prior.resumed_by_retired(logical, &source.session_id) =>
            {
                return Err("handoff binding belongs to another execution".into());
            }
            (_, SpawnNonceMarker::Unreadable) => {
                return Err("handoff execution marker unreadable".into());
            }
            _ => (),
        }
    } else {
        uuid::Uuid::parse_str(&source.session_id)
            .map_err(|_| "handoff native session ID is invalid")?;
    }
    let metadata = match std::fs::metadata(&source.path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut selected = fallback(Some(latest.clone()));
            if !legacy {
                selected.session = None;
                selected.missing = Some(source);
            }
            return Ok(selected);
        }
        Err(error) => return Err(error.to_string()),
    };
    let observed = file_identity(&metadata);
    let renumbered = match file_match(&source, observed) {
        FileMatch::Exact => None,
        matched @ (FileMatch::Renumbered | FileMatch::Other) => {
            let own = if matched == FileMatch::Renumbered {
                verified_file(&source, pinned_at)?
            } else {
                None
            };
            let ended = prior
                .end_reason(logical, (nonce, &source.session_id), true)
                .is_some();
            match (own, ended) {
                (Some(verified), true) if file_match(&verified, observed) == FileMatch::Exact => {
                    Some(verified)
                }
                (None, true) => {
                    return Ok(Selection {
                        replaced: Some(source.session_id),
                        ..Default::default()
                    });
                }
                _ => return Err("handoff transcript identity changed".into()),
            }
        }
    };
    let retired = !legacy && nonce.is_some_and(|nonce| prior.retired(nonce));
    if needs_pin && !legacy {
        records = read()?;
    }
    let marker = context::observe_spawn_nonce_marker(logical);
    let target = (!legacy).then(|| {
        let pin = records.iter().rfind(|event| {
            event.tmux_session == logical && event.provider == "claude" && Some(event.committed_at) == pinned_at
                && matches!(&event.new, BindingTarget::Source(file) | BindingTarget::Resolved { source: file, .. } if *file == source)
        })?;
        let nonce = pin.execution_nonce.as_deref()?;
        if !matches!(&marker, context::SpawnNonceMarker::Known(current) if current == nonce) {
            return None;
        }
        let reboot_handoff = renumbered.is_some();
        let prior_end = prior.end_reason(logical, (Some(nonce), &source.session_id), reboot_handoff)?;
        Some(Approval { source: source.clone(), pin: pin.clone(), prior_end, reboot_handoff })
    }).flatten();
    let session = if legacy {
        original.map(str::to_string)
    } else {
        Some(source.session_id)
    };
    Ok(Selection {
        session,
        retired,
        binding: bound_event(&records, logical).cloned(),
        target,
        renumbered,
        ..Default::default()
    })
}

fn ended_tmux_execution(
    logical: &str,
    earlier: &mut dyn session_handoff::EarlierExecution,
    allow_unmarked: bool,
) -> bool {
    let marker = read_host_kind_marker(logical);
    (marker == HostKindMarker::Known(crate::domain::host_observation::HostKind::Tmux)
        || (allow_unmarked && marker == HostKindMarker::Absent))
        && earlier.liveness() == session_handoff::Liveness::Ended
}

/// What can prove that the execution which logged a binding has ended.
pub(super) struct PriorExecution<'a> {
    pub(super) earlier: &'a mut dyn session_handoff::EarlierExecution,
    pub(super) owner: &'a HostedOwner,
    pub(super) row: Option<&'a HostedRecord>,
}

impl PriorExecution<'_> {
    fn end_reason(
        &mut self,
        logical: &str,
        (nonce, session): (Option<&str>, &str),
        reboot_handoff: bool,
    ) -> Option<&'static str> {
        let allow_unmarked = reboot_handoff && matches!(self.row, Some(HostedRecord::Legacy));
        if nonce.is_some_and(|nonce| self.retired(nonce))
            || self.resumed_by_retired(logical, session)
        {
            Some("herdr_retired")
        } else if ended_tmux_execution(logical, self.earlier, allow_unmarked) {
            Some("tmux_ended")
        } else if reboot_handoff && self.marked_before_boot(logical, nonce) {
            Some("host_rebooted")
        } else {
            None
        }
    }

    fn marked_before_boot(&mut self, logical: &str, nonce: Option<&str>) -> bool {
        use crate::services::claude_tui::source_verify::before_boot;
        if !matches!(self.row, None | Some(HostedRecord::Legacy))
            || self.earlier.liveness() != session_handoff::Liveness::Ended
        {
            return false;
        }
        let context::SpawnNonceMarker::Known(marked) = context::observe_spawn_nonce_marker(logical)
        else {
            return false;
        };
        nonce == Some(marked.as_str())
            && context::execution_context("claude", &marked).is_ok_and(|launch| {
                before_boot(launch.created_at)
                    && launch.tmux_session == logical
                    && launch.owner_runtime_root == self.owner.runtime_root
                    && launch.host == context::stable_host_identity()
            })
    }

    fn resumed_by_retired(&self, logical: &str, session: &str) -> bool {
        let Some(HostedRecord::Known(record)) = self.row else {
            return false;
        };
        self.retired(&record.execution_nonce)
            && context::execution_context("claude", &record.execution_nonce).is_ok_and(|launch| {
                launch.launch_mode == "resume"
                    && launch.tmux_session == logical
                    && launch.expected_native_session_id.as_deref() == Some(session)
            })
    }

    /// Whether the channel's row names execution `nonce` of this owner Retired: that state is
    /// written only for a confirmed-ended execution of its owner and nonce.
    fn retired(&self, nonce: &str) -> bool {
        matches!(self.row, Some(HostedRecord::Known(record))
            if record.state == HostedState::Retired
                && record.owner == *self.owner
                && record.execution_nonce == nonce)
    }
}

/// A Herdr resume logs its own SessionStart as a stat; the pin stays unverified until a same-session
/// hook proves it or it re-pins a renumbered one. Once the row names it Retired, it is pinned now.
fn pin_retired_resume(
    channel: u64,
    logical: &str,
    latest: &crate::services::tui_prompt_dedupe::binding_events::BindingEvent,
    prior: &PriorExecution<'_>,
) -> Result<Option<crate::services::tui_prompt_dedupe::binding_events::PinnedAt>, String> {
    use crate::services::claude_tui::source_verify::{
        Observation, PinJudgment, judge_pin, observe_transcript,
    };
    use crate::services::tui_prompt_dedupe::binding_context::{
        SpawnNonceMarker, execution_context, observe_spawn_nonce_marker,
    };
    use crate::services::tui_prompt_dedupe::binding_events::{
        self as events, BindingCause, BindingTarget, CauseSource, Committed, Proposal,
    };
    let (BindingTarget::Source(source) | BindingTarget::Resolved { source, .. }) = &latest.new
    else {
        return Ok(None);
    };
    let (Some(nonce), Some(path)) = (latest.execution_nonce.as_deref(), source.path.to_str())
    else {
        return Ok(None);
    };
    let resumed = latest.cause == BindingCause::Resume
        && latest.evidence.hook_event.as_deref() == Some("session_start");
    // The start must be the one that execution's own launch context resumed, as its hook was.
    let own = execution_context("claude", nonce).is_ok_and(|context| {
        context.launch_mode == "resume"
            && context.tmux_session == logical
            && context.channel_id == Some(channel)
            && context.expected_native_session_id.as_deref() == Some(source.session_id.as_str())
    });
    let marked = observe_spawn_nonce_marker(logical) == SpawnNonceMarker::Known(nonce.to_owned());
    if !(resumed && own && marked && prior.retired(nonce)) {
        return Ok(None);
    }
    let opened = observe_transcript(&source.path);
    let seen = Observation::Opened(opened.as_ref());
    let pinned_at = Some(latest.committed_at);
    let judged = judge_pin(
        Some(source),
        pinned_at,
        &source.session_id,
        &source.path,
        seen,
    );
    let PinJudgment::Verified(verified) = judged else {
        return Ok(None);
    };
    if !events::codex::source_file_matches(&verified) {
        return Ok(None);
    }
    let proposal = Proposal {
        channel_id: channel,
        provider: "claude",
        tmux_session: logical,
        session_id: Some(&source.session_id),
        path,
        replaced: None,
        cause: CauseSource::Observed,
        hook: None,
    };
    let committed = session_host::with_tmux_source_authority(logical, |_| {
        events::record_verified(&proposal, &verified)
    })
    .map_err(|e| e.to_string())?;
    if !matches!(committed, Committed::Appended | Committed::Unchanged) {
        return Ok(None);
    }
    let (pin, _) =
        events::claude_history_at(channel, logical, Some(nonce)).map_err(|e| e.to_string())?;
    Ok(pin)
}

fn verified_file(
    source: &events::SourceId,
    pinned_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<Option<events::SourceId>, String> {
    use crate::services::claude_tui::source_verify::{
        Observation, PinJudgment, judge_pin, observe_transcript,
    };
    let opened = observe_transcript(&source.path);
    let seen = Observation::Opened(opened.as_ref());
    let path = source.path.as_path();
    match judge_pin(Some(source), pinned_at, &source.session_id, path, seen) {
        PinJudgment::Verified(source) => Ok(Some(source)),
        PinJudgment::Anomaly | PinJudgment::Foreign | PinJudgment::Unidentified => Ok(None),
        PinJudgment::Recheck => Err("handoff transcript unreadable; retry verification".into()),
        PinJudgment::Unpinned | PinJudgment::Pending | PinJudgment::Renumbered => {
            Err("handoff transcript identity unproven".into())
        }
    }
}

pub(super) async fn promote_auth(turn: &HerdrTurn<'_>, id: i64, nonce: &str) -> Result<(), String> {
    let Some((native, profile)) = resume_plan::bound_auth_pg(turn.pool, id, nonce)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(());
    };
    let logical = &turn.owner.logical_key;
    session_host::with_tmux_source_authority(logical, |_| {
        if !matches!(context::observe_spawn_nonce_marker(logical), context::SpawnNonceMarker::Known(current) if current == nonce)
            || crate::services::tui_prompt_dedupe::herdr_listing(logical) != Some((nonce.to_owned(), true))
            || !latest_logged(turn.channel_id, logical).is_some_and(|event| event.execution_nonce.as_deref() == Some(nonce)
                && matches!(event.new, BindingTarget::Source(file) | BindingTarget::Resolved { source: file, .. } if file.session_id == native && verified_file(&file, None).ok().flatten().is_some()))
        {
            return Ok(());
        }
        crate::services::tmux_common::write_claude_session_auth(logical, &native, &profile)
    })
}

#[cfg(all(unix, any(test, feature = "test-support")))]
pub fn missing_relaunch_binding_for_test(
    channel: u64,
    logical: &str,
    row: &HostedRecord,
) -> Result<Option<BindingEvent>, String> {
    struct Ended;
    impl EarlierExecution for Ended {
        fn liveness(&mut self) -> session_handoff::Liveness {
            session_handoff::Liveness::Ended
        }

        fn send_exit(&mut self) -> session_handoff::ExitSend {
            panic!("the missing binding check never sends a key");
        }
    }
    let HostedRecord::Known(record) = row else {
        return Ok(None);
    };
    let mut prior = PriorExecution {
        earlier: &mut Ended,
        owner: &record.owner,
        row: Some(row),
    };
    let selected = select_session(channel, logical, None, &mut prior)?;
    Ok(selected.missing.and(selected.binding))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected_session(
        channel: u64,
        logical: &str,
        original: Option<&str>,
        prior: &mut PriorExecution<'_>,
    ) -> Result<(Option<String>, bool), String> {
        select_session(channel, logical, original, prior)
            .map(|selected| (selected.session, selected.retired))
    }
    #[test]
    fn launch_stage_preserves_scheduling_refusals() {
        let held = "NotSent(\"writer_held\")".to_string();
        assert_eq!(launch_error("auth_overlay", held.clone()), held);
        assert_eq!(
            launch_error("auth_overlay", "forced failure".into()),
            "herdr launch auth_overlay: forced failure"
        );
    }

    use crate::services::tui_prompt_dedupe::binding_events as events;
    use std::os::unix::fs::MetadataExt;
    struct Log {
        root: tempfile::TempDir,
        old: Option<PathBuf>,
        channel: u64,
        logical: &'static str,
        rows: Vec<serde_json::Value>,
    }
    impl Log {
        fn new(channel: u64) -> Self {
            let root = tempfile::tempdir().unwrap();
            let old = events::test_root();
            events::set_test_root(Some(root.path()));
            std::fs::create_dir(root.path().join("binding_events")).unwrap();
            Self {
                root,
                old,
                channel,
                logical: "i8077-durable-native",
                rows: vec![],
            }
        }
        fn source(&self, id: &str) -> events::SourceId {
            let path = self.root.path().join(format!("{id}.jsonl"));
            std::fs::write(&path, b"{}\n").unwrap();
            let meta = std::fs::metadata(&path).unwrap();
            events::SourceId {
                session_id: id.into(),
                path,
                dev: meta.dev(),
                ino: meta.ino(),
            }
        }
        fn push(&mut self, target: events::BindingTarget) {
            let at = chrono::Utc::now();
            let event = events::BindingEvent {
                seq: self.rows.len() as u64 + 1,
                channel_id: self.channel,
                provider: "claude".into(),
                tmux_session: self.logical.into(),
                execution_nonce: Some("old-execution".into()),
                old: None,
                new: target,
                cause: events::BindingCause::Continuation,
                parent_hint: None,
                evidence: events::BindingEvidence {
                    hook_event: Some("session_start".into()),
                    received_at: at,
                },
                committed_at: at,
            };
            let mut row = serde_json::to_value(event).unwrap();
            row["verified"] = true.into();
            self.rows.push(row);
            events::forget_channel_for_tests(self.channel);
            let bytes = self
                .rows
                .iter()
                .map(|r| serde_json::to_string(r).unwrap() + "\n")
                .collect::<String>();
            std::fs::write(self.path(), bytes).unwrap();
        }
        fn path(&self) -> PathBuf {
            self.root
                .path()
                .join("binding_events")
                .join(format!("{}.log", self.channel))
        }
    }
    struct Earlier(Liveness);
    impl session_handoff::EarlierExecution for Earlier {
        fn liveness(&mut self) -> Liveness {
            self.0.clone()
        }
        fn send_exit(&mut self) -> session_handoff::ExitSend {
            panic!("the binding check never types into the old pane")
        }
    }
    use session_handoff::Liveness;
    fn owner() -> HostedOwner {
        HostedOwner {
            provider: "claude".into(),
            discord_token_hash: "synthetic".into(),
            channel_id: "8177".into(),
            logical_key: "i8077-durable-native".into(),
            owner_node: "node".into(),
            runtime_root: "/root".into(),
        }
    }
    /// The judgment with only the tmux proof available, as every channel without a hosted row.
    fn current_session(
        channel: u64,
        logical: &str,
        original: Option<&str>,
        earlier: &mut Earlier,
    ) -> Result<Option<String>, String> {
        let owner = owner();
        let mut prior = PriorExecution {
            earlier,
            owner: &owner,
            row: None,
        };
        selected_session(channel, logical, original, &mut prior).map(|(session, retired_native)| {
            assert!(
                !retired_native,
                "a channel without a hosted row cannot skip legacy close"
            );
            session
        })
    }
    impl Drop for Log {
        fn drop(&mut self) {
            events::forget_channel_for_tests(self.channel);
            events::set_test_root(self.old.as_deref());
        }
    }
    #[test]
    fn resume_uses_durable_continuation_instead_of_the_original_argv_or_cache_uuid() {
        let root_guard = crate::config::TestRuntimeRootGuard::new();
        let mut log = Log::new(8077011);
        let argv = uuid::Uuid::new_v4().to_string();
        let cached = uuid::Uuid::new_v4().to_string();
        let previous = log.source(&cached);
        log.push(events::BindingTarget::Source(previous.clone()));
        let continued = uuid::Uuid::new_v4().to_string();
        let source = log.source(&continued);
        crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
            log.logical,
            TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::ClaudeTui,
                output_path: previous.path.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some(cached),
                last_offset: 0,
                relay_last_offset: None,
            },
        );
        log.push(events::BindingTarget::Pending {
            payload_session_id: continued.clone(),
            payload_transcript_path: Some(source.path.display().to_string()),
        });
        assert!(
            current_session(
                log.channel,
                log.logical,
                Some(&argv),
                &mut Earlier(Liveness::Running)
            )
            .is_err()
        );
        log.push(events::BindingTarget::Resolved {
            pending_seq: 2,
            source,
        });
        assert_eq!(
            current_session(
                log.channel,
                log.logical,
                Some(&argv),
                &mut Earlier(Liveness::Running)
            )
            .unwrap(),
            Some(continued.clone())
        );
        log.push(events::BindingTarget::Rejected {
            payload_session_id: argv.clone(),
            payload_transcript_path: None,
            reason: "audit only".into(),
        });
        assert_eq!(
            current_session(
                log.channel,
                log.logical,
                Some(&argv),
                &mut Earlier(Liveness::Running)
            )
            .unwrap(),
            Some(continued)
        );
        drop(root_guard);
    }
    #[test]
    fn tmux_stat_registration_resumes_without_a_verified_hook_pin() {
        let _root_guard = crate::config::TestRuntimeRootGuard::new();
        for nonce in [None, Some("a".repeat(32))] {
            let log = Log::new(8077013);
            let original = uuid::Uuid::new_v4().to_string();
            let source = log.source(&original);
            let marker = session_host::session_temp_path(log.logical, "spawn_nonce");
            if let Some(nonce) = &nonce {
                std::fs::write(&marker, nonce).unwrap();
            }
            crate::services::tui_prompt_dedupe::register_tmux_channel(log.logical, log.channel);
            crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
                log.logical,
                TuiRuntimeBinding {
                    runtime_kind: RuntimeHandoffKind::ClaudeTui,
                    output_path: source.path.display().to_string(),
                    relay_output_path: None,
                    input_fifo_path: None,
                    session_id: nonce.as_ref().map(|_| original.clone()),
                    last_offset: 0,
                    relay_last_offset: None,
                },
            );
            let records = events::records_strict(log.channel).unwrap().unwrap();
            assert!(!records.is_empty());
            assert_eq!(records.last().unwrap().execution_nonce, nonce);
            assert!(
                events::claude_history(log.channel, log.logical, nonce.as_deref())
                    .unwrap()
                    .0
                    .is_none()
            );
            assert_eq!(
                current_session(
                    log.channel,
                    log.logical,
                    Some(&original),
                    &mut Earlier(Liveness::Running)
                )
                .unwrap(),
                Some(original.clone())
            );
            if let Some(nonce) = &nonce {
                std::fs::write(&marker, "b".repeat(32)).unwrap();
                assert!(
                    current_session(
                        log.channel,
                        log.logical,
                        Some(&original),
                        &mut Earlier(Liveness::Running)
                    )
                    .is_err()
                );
                std::fs::write(&marker, nonce).unwrap();
            } else {
                std::fs::write(&marker, "b".repeat(32)).unwrap();
                assert_eq!(
                    current_session(
                        log.channel,
                        log.logical,
                        Some(&original),
                        &mut Earlier(Liveness::Running)
                    )
                    .unwrap(),
                    Some(original.clone())
                );
                std::fs::remove_file(&marker).unwrap();
            }
            std::fs::rename(&source.path, source.path.with_extension("old")).unwrap();
            std::fs::write(&source.path, b"{}\n").unwrap();
            assert!(
                current_session(
                    log.channel,
                    log.logical,
                    Some(&original),
                    &mut Earlier(Liveness::Running)
                )
                .is_err()
            );
        }
    }

    #[test]
    fn an_unlogged_tmux_resume_marker_yields_the_binding_only_once_its_tmux_ended() {
        let _root_guard = crate::config::TestRuntimeRootGuard::new();
        let log = Log::new(8177001);
        let original = uuid::Uuid::new_v4().to_string();
        let source = log.source(&original);
        let marker = session_host::session_temp_path(log.logical, "spawn_nonce");
        let host = session_host::session_temp_path(log.logical, "host_kind");
        std::fs::write(&marker, "a".repeat(32)).unwrap();
        crate::services::tui_prompt_dedupe::register_tmux_channel(log.logical, log.channel);
        crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
            log.logical,
            TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::ClaudeTui,
                output_path: source.path.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some(original.clone()),
                last_offset: 0,
                relay_last_offset: None,
            },
        );
        // The later tmux resume of the same transcript replaced the marker without a record.
        std::fs::write(&marker, "b".repeat(32)).unwrap();
        let judged = |host_kind: &str, liveness: Liveness| {
            std::fs::write(&host, host_kind).unwrap();
            current_session(
                log.channel,
                log.logical,
                Some(&original),
                &mut Earlier(liveness),
            )
        };
        assert_eq!(judged("tmux", Liveness::Ended), Ok(Some(original.clone())));
        let refused = Err("handoff binding belongs to another execution".to_string());
        assert_eq!(judged("tmux", Liveness::Running), refused);
        assert_eq!(judged("tmux", Liveness::Unknown("probe".into())), refused);
        assert_eq!(judged("herdr", Liveness::Ended), refused);
    }

    /// The channel's hosted row naming execution `nonce` of `owner` in `state`.
    fn hosted_row(owner: HostedOwner, nonce: &str, state: HostedState) -> HostedRecord {
        use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, SourceRef};
        let source = SourceRef {
            runtime_root: owner.runtime_root.clone(),
            channel: owner.channel_id.clone(),
            provider: owner.provider.clone(),
            logical_key: owner.logical_key.clone(),
            execution_nonce: nonce.into(),
            initial_source: None,
            baseline_event_seq: None,
        };
        let mut record = HostedExecution::pending(owner, nonce.into(), source);
        record.state = state;
        HostedRecord::Known(record)
    }

    #[test]
    fn only_the_same_retired_native_owner_and_nonce_skip_legacy_close() {
        let _root_guard = crate::config::TestRuntimeRootGuard::new();
        let mut log = Log::new(8212201);
        let session = uuid::Uuid::new_v4().to_string();
        log.push(events::BindingTarget::Source(log.source(&session)));
        let nonce = "old-execution";
        let retired = hosted_row(owner(), nonce, HostedState::Retired);
        let bound = hosted_row(owner(), nonce, HostedState::Bound);
        let pending = hosted_row(owner(), nonce, HostedState::Pending);
        let other_nonce = hosted_row(owner(), "another-execution", HostedState::Retired);
        let mut foreign = owner();
        foreign.discord_token_hash = "another-bot".into();
        let other_owner = hosted_row(foreign, nonce, HostedState::Retired);
        for (label, row, expected) in [
            ("same retired", Some(&retired), true),
            ("bound", Some(&bound), false),
            ("pending", Some(&pending), false),
            ("other nonce", Some(&other_nonce), false),
            ("other owner", Some(&other_owner), false),
            ("no row", None, false),
        ] {
            let owner = owner();
            let mut earlier = Earlier(Liveness::Ended);
            let mut prior = PriorExecution {
                earlier: &mut earlier,
                owner: &owner,
                row,
            };
            assert_eq!(
                selected_session(log.channel, log.logical, Some(&session), &mut prior),
                Ok((Some(session.clone()), expected)),
                "{label}: the verified native source is otherwise unchanged"
            );
        }
        let mut legacy = log.rows.last().unwrap().clone();
        legacy["evidence"]["hook_event"] = serde_json::Value::Null;
        legacy["verified"] = false.into();
        std::fs::write(log.path(), format!("{legacy}\n")).unwrap();
        events::forget_channel_for_tests(log.channel);
        let owner = owner();
        let mut earlier = Earlier(Liveness::Ended);
        let mut prior = PriorExecution {
            earlier: &mut earlier,
            owner: &owner,
            row: Some(&retired),
        };
        assert_eq!(
            selected_session(log.channel, log.logical, Some(&session), &mut prior),
            Ok((Some(session), false)),
            "Legacy never bypasses its close policy"
        );
    }

    /// Rewrites every logged source as if a host reboot after the record renumbered its volume.
    fn renumber_record(log: &Log, dev_shift: u64, ino_shift: u64, pin_before_boot: bool) {
        let text = std::fs::read_to_string(log.path()).unwrap();
        let mut rows = String::new();
        for line in text.lines() {
            let mut row: serde_json::Value = serde_json::from_str(line).unwrap();
            let source = &mut row["new"]["source"];
            source["dev"] = (source["dev"].as_u64().unwrap() + dev_shift).into();
            source["ino"] = (source["ino"].as_u64().unwrap() + ino_shift).into();
            row["committed_at"] = if pin_before_boot {
                "2000-01-01T00:00:00Z".into()
            } else {
                chrono::Utc::now().to_rfc3339().into()
            };
            rows.push_str(&format!("{row}\n"));
        }
        std::fs::write(log.path(), rows).unwrap();
        events::forget_channel_for_tests(log.channel);
    }

    #[test]
    fn a_reboot_renumbered_transcript_resumes_only_as_its_own_file_after_its_tmux_ended() {
        let session = uuid::Uuid::new_v4().to_string();
        let marker_nonce = "c".repeat(32);
        let judged = |first: &str,
                      dev_shift: u64,
                      ino_shift: u64,
                      host_kind: Option<&str>,
                      liveness: Liveness| {
            let _root_guard = crate::config::TestRuntimeRootGuard::new();
            let log = Log::new(8177002);
            let path = log.root.path().join(format!("{session}.jsonl"));
            std::fs::write(
                &path,
                format!("{}\n", serde_json::json!({"sessionId": first})),
            )
            .unwrap();
            let marker = session_host::session_temp_path(log.logical, "spawn_nonce");
            let host = session_host::session_temp_path(log.logical, "host_kind");
            std::fs::write(&marker, &marker_nonce).unwrap();
            if let Some(kind) = host_kind {
                std::fs::write(&host, kind).unwrap();
            }
            crate::services::tui_prompt_dedupe::register_tmux_channel(log.logical, log.channel);
            crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
                log.logical,
                TuiRuntimeBinding {
                    runtime_kind: RuntimeHandoffKind::ClaudeTui,
                    output_path: path.display().to_string(),
                    relay_output_path: None,
                    input_fifo_path: None,
                    session_id: Some(session.clone()),
                    last_offset: 0,
                    relay_last_offset: None,
                },
            );
            renumber_record(&log, dev_shift, ino_shift, true);
            let mut prior = PriorExecution {
                earlier: &mut Earlier(liveness),
                owner: &owner(),
                row: Some(&HostedRecord::Legacy),
            };
            selected_session(log.channel, log.logical, Some(&session), &mut prior)
        };
        let changed = Err("handoff transcript identity changed".to_string());
        assert_eq!(
            judged(&session, 1, 0, None, Liveness::Ended),
            Ok((Some(session.clone()), false))
        );
        assert_eq!(
            judged(&session, 1, 0, Some("tmux"), Liveness::Ended),
            Ok((Some(session.clone()), false))
        );
        assert_eq!(judged(&session, 1, 0, None, Liveness::Running), changed);
        assert_eq!(
            judged(&session, 1, 0, Some("herdr"), Liveness::Ended),
            changed
        );
        assert_eq!(
            judged("another-session", 1, 0, None, Liveness::Ended),
            Ok((None, false))
        );
        assert_eq!(
            judged(&session, 1, 1, None, Liveness::Ended),
            Ok((None, false))
        );
    }

    #[test]
    fn a_reboot_renumbered_transcript_of_a_herdr_execution_resumes_only_once_its_own_row_is_retired()
     {
        let _root_guard = crate::config::TestRuntimeRootGuard::new();
        let session = uuid::Uuid::new_v4().to_string();
        let nonce = "d".repeat(32);
        let row = hosted_row;
        let judged = |first: &str, ino_shift: u64, row: Option<&HostedRecord>, pin_before_boot| {
            let log = Log::new(8177003);
            let path = log.root.path().join(format!("{session}.jsonl"));
            let first = serde_json::json!({"sessionId": first});
            std::fs::write(&path, format!("{first}\n")).unwrap();
            let temp = |ext| session_host::session_temp_path(log.logical, ext);
            std::fs::write(temp("spawn_nonce"), &nonce).unwrap();
            std::fs::write(temp("host_kind"), "herdr").unwrap();
            crate::services::tui_prompt_dedupe::register_tmux_channel(log.logical, log.channel);
            crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
                log.logical,
                TuiRuntimeBinding {
                    runtime_kind: RuntimeHandoffKind::ClaudeTui,
                    output_path: path.display().to_string(),
                    relay_output_path: None,
                    input_fifo_path: None,
                    session_id: Some(session.clone()),
                    last_offset: 0,
                    relay_last_offset: None,
                },
            );
            renumber_record(&log, 1, ino_shift, pin_before_boot);
            let owner = owner();
            let earlier = &mut Earlier(Liveness::Ended);
            let mut prior = PriorExecution {
                earlier,
                owner: &owner,
                row,
            };
            selected_session(log.channel, log.logical, Some(&session), &mut prior).map(
                |(session, retired_native)| {
                    assert!(
                        !retired_native,
                        "a legacy stat keeps its close policy even when retirement permits resume"
                    );
                    session
                },
            )
        };
        let retired = row(owner(), &nonce, HostedState::Retired);
        let changed = Err("handoff transcript identity changed".to_string());
        assert_eq!(
            judged(&session, 0, Some(&retired), true),
            Ok(Some(session.clone()))
        );
        assert_eq!(judged(&session, 0, None, true), changed);
        let bound = row(owner(), &nonce, HostedState::Bound);
        assert_eq!(judged(&session, 0, Some(&bound), true), changed);
        let other_nonce = row(owner(), &"e".repeat(32), HostedState::Retired);
        assert_eq!(judged(&session, 0, Some(&other_nonce), true), changed);
        let mut stranger = owner();
        stranger.discord_token_hash = "another-bot".into();
        let other_owner = row(stranger, &nonce, HostedState::Retired);
        assert_eq!(judged(&session, 0, Some(&other_owner), true), changed);
        assert_eq!(judged("another-session", 0, Some(&retired), true), Ok(None));
        assert_eq!(judged(&session, 1, Some(&retired), true), Ok(None));
        assert_eq!(judged(&session, 0, Some(&retired), false), Ok(None));
    }

    /// What a Herdr resume's own start leaves: its launch context, marker and a stat record of it.
    struct ResumeStart {
        session: String,
        nonce: String,
        first: String,
        cause: events::BindingCause,
        logged_nonce: Option<String>,
        marker: String,
        context_session: String,
        readable: bool,
    }

    impl ResumeStart {
        fn new(session: &str) -> Self {
            let nonce = "d".repeat(32);
            Self {
                session: session.into(),
                first: session.into(),
                cause: events::BindingCause::Resume,
                logged_nonce: Some(nonce.clone()),
                marker: nonce.clone(),
                context_session: session.into(),
                readable: true,
                nonce,
            }
        }

        /// Logs the start, then judges it after a reboot moving the recorded identity by `shift`.
        fn judged(
            &self,
            shift: (u64, u64),
            row: Option<&HostedRecord>,
        ) -> Result<Option<String>, String> {
            use crate::services::tui_prompt_dedupe::binding_context::BindingContext;
            let log = Log::new(8177004);
            let path = log.root.path().join(format!("{}.jsonl", self.session));
            let first = serde_json::json!({"sessionId": self.first});
            std::fs::write(&path, format!("{first}\n")).unwrap();
            let temp = |ext| session_host::session_temp_path(log.logical, ext);
            std::fs::write(temp("spawn_nonce"), &self.marker).unwrap();
            std::fs::write(temp("host_kind"), "herdr").unwrap();
            let context = BindingContext {
                schema: 1,
                provider: "claude".into(),
                created_at: chrono::Utc::now(),
                execution_nonce: self.nonce.clone(),
                tmux_session: log.logical.into(),
                channel_id: Some(log.channel),
                owner_runtime_root: "/root".into(),
                host: None,
                expected_native_session_id: Some(self.context_session.clone()),
                launch_mode: "resume".into(),
                provider_root: None,
                first_prompt_digest: None,
                source_policy: None,
                resume_start: None,
            };
            let own = crate::services::tui_prompt_dedupe::binding_context::context_path(
                "claude",
                &self.nonce,
            )
            .unwrap();
            std::fs::create_dir_all(own.parent().unwrap()).unwrap();
            std::fs::write(&own, serde_json::to_vec(&context).unwrap()).unwrap();
            let meta = std::fs::metadata(&path).unwrap();
            let at = chrono::Utc::now();
            let event = events::BindingEvent {
                seq: 1,
                channel_id: log.channel,
                provider: "claude".into(),
                tmux_session: log.logical.into(),
                execution_nonce: self.logged_nonce.clone(),
                old: None,
                new: events::BindingTarget::Source(events::SourceId {
                    session_id: self.session.clone(),
                    path: path.clone(),
                    dev: meta.dev(),
                    ino: meta.ino(),
                }),
                cause: self.cause,
                parent_hint: None,
                evidence: events::BindingEvidence {
                    hook_event: Some("session_start".into()),
                    received_at: at,
                },
                committed_at: at,
            };
            let row_json = serde_json::to_string(&event).unwrap();
            std::fs::write(log.path(), format!("{row_json}\n")).unwrap();
            events::forget_channel_for_tests(log.channel);
            if shift != (0, 0) {
                renumber_record(&log, shift.0, shift.1, true);
            }
            use std::os::unix::fs::PermissionsExt;
            let mode =
                |bits| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(bits));
            if !self.readable {
                mode(0o000).unwrap();
            }
            let owner = owner();
            let earlier = &mut Earlier(Liveness::Ended);
            let mut prior = PriorExecution {
                earlier,
                owner: &owner,
                row,
            };
            let judged = selected_session(log.channel, log.logical, None, &mut prior).map(
                |(session, retired_native)| {
                    assert!(
                        retired_native,
                        "only the matching retired native proof admits this resume"
                    );
                    session
                },
            );
            mode(0o600).unwrap();
            std::fs::remove_file(own).unwrap();
            judged
        }
    }

    #[test]
    fn resume_start_only_then_explicit_terminate_resumes_with_closing_tombstone() {
        let _root_guard = crate::config::TestRuntimeRootGuard::new();
        let session = uuid::Uuid::new_v4().to_string();
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let mut start = ResumeStart::new(&session);
        start.nonce.clone_from(&nonce);
        start.marker.clone_from(&nonce);
        start.logged_nonce = Some(nonce.clone());
        session_host::shut_execution_for_test(&nonce);
        let retired = hosted_row(owner(), &nonce, HostedState::Retired);
        assert_eq!(start.judged((0, 0), Some(&retired)), Ok(Some(session)));
        assert!(session_host::execution_closing(&nonce));
    }

    fn idle_herdr_pin(
        log: &Log,
        nonce: &str,
        started: chrono::DateTime<chrono::Utc>,
        ino_shift: u64,
    ) -> String {
        use crate::services::tui_prompt_dedupe::binding_context::{BindingContext, context_path};
        let session = uuid::Uuid::new_v4().to_string();
        let path = log.root.path().join(format!("{session}.jsonl"));
        let first = serde_json::json!({"sessionId": session});
        std::fs::write(&path, format!("{first}\n")).unwrap();
        let temp = |ext| session_host::session_temp_path(log.logical, ext);
        std::fs::write(temp("spawn_nonce"), nonce).unwrap();
        std::fs::write(temp("host_kind"), "herdr").unwrap();
        let context = BindingContext {
            schema: 1,
            provider: "claude".into(),
            created_at: started,
            execution_nonce: nonce.into(),
            tmux_session: log.logical.into(),
            channel_id: Some(log.channel),
            owner_runtime_root: owner().runtime_root,
            host: context::stable_host_identity(),
            expected_native_session_id: None,
            launch_mode: "fresh".into(),
            provider_root: None,
            first_prompt_digest: None,
            source_policy: None,
            resume_start: None,
        };
        let own = context_path("claude", nonce).unwrap();
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::write(&own, serde_json::to_vec(&context).unwrap()).unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        let at = chrono::Utc::now();
        let event = events::BindingEvent {
            seq: 1,
            channel_id: log.channel,
            provider: "claude".into(),
            tmux_session: log.logical.into(),
            execution_nonce: Some(nonce.into()),
            old: None,
            new: events::BindingTarget::Source(events::SourceId {
                session_id: session.clone(),
                path,
                dev: meta.dev(),
                ino: meta.ino(),
            }),
            cause: events::BindingCause::Continuation,
            parent_hint: None,
            evidence: events::BindingEvidence {
                hook_event: Some("session_start".into()),
                received_at: at,
            },
            committed_at: at,
        };
        let mut row = serde_json::to_value(event).unwrap();
        row["verified"] = true.into();
        std::fs::write(log.path(), format!("{row}\n")).unwrap();
        events::forget_channel_for_tests(log.channel);
        renumber_record(log, 1, ino_shift, true);
        session
    }

    #[test]
    fn a_herdr_session_idle_across_a_reboot_resumes_or_starts_fresh_once_without_a_recorded_end() {
        let _root_guard = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let _instance = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_INSTANCE_ID",
            std::ffi::OsStr::new("i9285-reboot-fixture"),
        );
        let boot = chrono::Utc::now();
        let _boot = crate::services::claude_tui::source_verify::boot_time_for_tests(Some(boot));
        let nonce = "f".repeat(32);
        let owner = owner();
        let judged = |log: &Log, started, ino_shift| {
            let session = idle_herdr_pin(log, &nonce, started, ino_shift);
            let mut prior = PriorExecution {
                earlier: &mut Earlier(Liveness::Ended),
                owner: &owner,
                row: None,
            };
            let selected = select_session(log.channel, log.logical, None, &mut prior);
            (session, selected)
        };
        let before_boot = boot - chrono::TimeDelta::days(16);
        let log = Log::new(8928501);
        let (session, selected) = judged(&log, before_boot, 0);
        let selected = selected.unwrap();
        assert_eq!(selected.session, Some(session));
        assert_eq!(
            selected.target.map(|approval| approval.prior_end),
            Some("host_rebooted")
        );
        let bound = hosted_row(owner.clone(), &nonce, HostedState::Bound);
        let pending = hosted_row(owner.clone(), &nonce, HostedState::Pending);
        let other_nonce = "e".repeat(32);
        let other_execution = hosted_row(owner.clone(), &other_nonce, HostedState::Retired);
        let mut stranger = owner.clone();
        stranger.discord_token_hash = "another-bot".into();
        let other_owner = hosted_row(stranger, &nonce, HostedState::Retired);
        let unknown = HostedRecord::Unknown(serde_json::json!({}));
        let rejected = |liveness, row: Option<&HostedRecord>| {
            let mut prior = PriorExecution {
                earlier: &mut Earlier(liveness),
                owner: &owner,
                row,
            };
            assert_eq!(
                select_session(log.channel, log.logical, None, &mut prior)
                    .err()
                    .as_deref(),
                Some("handoff transcript identity changed")
            );
        };
        for row in [&bound, &pending, &other_execution, &other_owner, &unknown] {
            rejected(Liveness::Ended, Some(row));
        }
        rejected(Liveness::Running, None);
        rejected(Liveness::Unknown("test probe".into()), None);

        let context_path = context::context_path("claude", &nonce).unwrap();
        let launch = context::execution_context("claude", &nonce).unwrap();
        assert!(launch.host.is_some());
        for (key, value) in [
            ("tmux_session", "different-session"),
            ("owner_runtime_root", "/different-root"),
            ("host", "different-host"),
        ] {
            let mut alien = serde_json::to_value(&launch).unwrap();
            alien[key] = value.into();
            std::fs::write(&context_path, serde_json::to_vec(&alien).unwrap()).unwrap();
            rejected(Liveness::Ended, None);
        }
        std::fs::write(&context_path, serde_json::to_vec(&launch).unwrap()).unwrap();
        let other_context = context::BindingContext {
            execution_nonce: other_nonce.clone(),
            ..launch
        };
        let other_path = context::context_path("claude", &other_nonce).unwrap();
        std::fs::write(other_path, serde_json::to_vec(&other_context).unwrap()).unwrap();
        std::fs::write(
            session_host::session_temp_path(log.logical, "spawn_nonce"),
            &other_nonce,
        )
        .unwrap();
        rejected(Liveness::Ended, None);
        let log = Log::new(8928502);
        let after_boot = boot + chrono::TimeDelta::seconds(1);
        let (_, selected) = judged(&log, after_boot, 0);
        assert_eq!(
            selected.map(|selected| selected.session).unwrap_err(),
            "handoff transcript identity changed"
        );
        let log = Log::new(8928503);
        let (session, selected) = judged(&log, before_boot, 1);
        let selected = selected.unwrap();
        assert_eq!(selected.session, None);
        assert_eq!(selected.replaced.as_ref(), Some(&session));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let pool = {
            let _entered = runtime.enter();
            sqlx::postgres::PgPoolOptions::new()
                .acquire_timeout(std::time::Duration::from_millis(200))
                .connect_lazy("postgres://fixture@127.0.0.1:1/unused")
                .unwrap()
        };
        use crate::services::provider::session_prompt;
        let token = std::sync::Arc::new(CancelToken::new());
        session_prompt::arm(
            &token,
            None,
            &ProviderKind::Claude,
            log.channel,
            "turn",
            vec![],
        );
        session_prompt::arm_fallback(&token, |old| {
            let old = old.unwrap();
            assert!(old.path.is_none());
            format!("[직전 세션 session_id={}]", old.session_id)
        });
        let turn = HerdrTurn {
            pool: &pool,
            owner: owner.clone(),
            channel_id: log.channel,
            endpoint: HerdrLaunchEndpoint {
                execution_node: String::new(),
                config_key: String::new(),
                socket_addr: String::new(),
                herdr_session: String::new(),
            },
            row: None,
            prompt: "after reboot",
            working_dir: "/tmp",
            session_id: None,
            force_fresh: false,
            system_prompt: None,
            model: None,
            effort: None,
            hook_endpoint: None,
            cancel: Some(token),
        };
        let overlay = ProviderAuthOverlay::default_for(ProviderKind::Claude);
        for _ in 0..2 {
            let resumed = resumed_session(&turn, runtime.handle(), &overlay, &selected);
            let decision = resumed.unwrap();
            assert_eq!(decision.source, None);
            let system = decision.instructions(&turn).unwrap();
            assert_eq!(system.as_ref(), format!("[직전 세션 session_id={session}]"));
            assert_eq!(turn.prompt, "after reboot");
        }
        assert_eq!(
            super::super::super::fresh_notice::posted_for_tests(&session),
            1
        );
    }

    #[test]
    fn a_deleted_verified_pin_starts_fresh_but_a_read_error_still_refuses() {
        let root_guard = crate::config::TestRuntimeRootGuard::new();
        let mut log = Log::new(9299001);
        let parent = root_guard.path().join("claude-project");
        std::fs::create_dir(&parent).unwrap();
        let session = uuid::Uuid::new_v4().to_string();
        let path = parent.join(format!("{session}.jsonl"));
        std::fs::write(&path, b"{}\n").unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        let source = events::SourceId {
            session_id: session,
            path,
            dev: meta.dev(),
            ino: meta.ino(),
        };
        log.push(events::BindingTarget::Source(source.clone()));
        let mut prior = PriorExecution {
            earlier: &mut Earlier(Liveness::Ended),
            owner: &owner(),
            row: Some(&HostedRecord::Legacy),
        };
        std::fs::remove_file(&source.path).unwrap();
        let different = uuid::Uuid::new_v4().to_string();
        let selected =
            select_session(log.channel, log.logical, Some(&different), &mut prior).unwrap();
        assert_eq!(selected.session, None);
        assert_eq!(selected.missing.as_ref(), Some(&source));
        assert!(selected.target.is_none());
        assert_eq!(selected.binding.as_ref().map(|row| row.seq), Some(1));

        std::fs::remove_dir(&parent).unwrap();
        std::fs::write(&parent, b"not a directory").unwrap();
        let unreadable = std::fs::metadata(&source.path).unwrap_err();
        assert_ne!(unreadable.kind(), std::io::ErrorKind::NotFound);
        assert_eq!(
            select_session(log.channel, log.logical, Some(&different), &mut prior).err(),
            Some(unreadable.to_string())
        );
    }

    #[test]
    fn a_reboot_renumbered_transcript_read_error_never_replaces_the_binding() {
        let _root_guard = crate::config::TestRuntimeRootGuard::new();
        let _boot = crate::services::claude_tui::source_verify::boot_time_for_tests(Some(
            chrono::Utc::now(),
        ));
        let mut log = Log::new(8928504);
        let session = uuid::Uuid::new_v4().to_string();
        let path = log.root.path().join(format!("{session}.jsonl"));
        std::fs::create_dir(&path).unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        log.push(events::BindingTarget::Source(events::SourceId {
            session_id: session.clone(),
            path,
            dev: meta.dev(),
            ino: meta.ino(),
        }));
        renumber_record(&log, 1, 0, true);
        std::fs::write(
            session_host::session_temp_path(log.logical, "host_kind"),
            "tmux",
        )
        .unwrap();
        let mut prior = PriorExecution {
            earlier: &mut Earlier(Liveness::Ended),
            owner: &owner(),
            row: Some(&HostedRecord::Legacy),
        };
        assert_eq!(
            prior.end_reason(log.logical, (None, &session), true),
            Some("tmux_ended")
        );
        assert_eq!(
            select_session(log.channel, log.logical, None, &mut prior)
                .err()
                .as_deref(),
            Some("handoff transcript unreadable; retry verification")
        );
    }
}
