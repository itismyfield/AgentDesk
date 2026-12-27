use std::cell::RefCell;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

use super::CodexHostedTurn;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedRecord, HostedState,
};
use crate::domain::host_observation::EffortResume;
use crate::services::tui_o::store::OStore;
use crate::services::tui_prompt_dedupe::binding_context::{
    BindingContext, ResumeStart, execution_context,
};
use crate::services::tui_prompt_dedupe::binding_events::{
    BindingTarget, SourceId, binding_events_since,
};

thread_local! {
    static OPERATION: RefCell<Option<String>> = const { RefCell::new(None) };
}

struct Restored(Option<String>);
impl Drop for Restored {
    fn drop(&mut self) {
        OPERATION.with(|slot| *slot.borrow_mut() = self.0.take());
    }
}

pub fn scope<R>(operation: Option<String>, turn: impl FnOnce() -> R) -> R {
    let Some(operation) = operation else {
        return turn();
    };
    let _restored = Restored(OPERATION.with(|slot| slot.borrow_mut().replace(operation)));
    turn()
}

pub(super) enum StartIntent {
    Fresh,
    Resume(String, ResumeStart),
    Fallback(Previous),
}

fn cleared_since(turn: &CodexHostedTurn<'_>, at: DateTime<Utc>) -> Result<bool, String> {
    use crate::db::dispatched_sessions::hosted_execution::resume_plan::cleared_since_pg;

    super::runtime()?
        .block_on(cleared_since_pg(turn.pool, &turn.owner, at))
        .map_err(|error| format!("codex resume: clear boundary unreadable: {error}"))
}

pub(super) fn resume_of(
    turn: &CodexHostedTurn<'_>,
    moved: Option<EffortResume>,
    effort: impl FnOnce() -> Result<Option<EffortResume>, String>,
    provider_root: &Path,
) -> Result<StartIntent, String> {
    if moved.is_none()
        && let Some(operation) = OPERATION.with(|slot| slot.borrow().clone())
    {
        let ended = capture(
            turn.channel_id,
            retired_predecessor(turn),
            operation.clone(),
        );
        let resumed = match ended {
            Ok(resumed) => Some(resumed),
            Err(_) => handed_on(turn, Some(operation))?,
        };
        return Ok(resumed.map_or_else(
            || after_retirement(turn, provider_root, None),
            |(id, boundary)| StartIntent::Resume(id, boundary),
        ));
    }
    if let Some(intent) = moved.map_or_else(effort, |moved| Ok(Some(moved)))? {
        if let Some(at) = intent.original {
            let source = crate::services::tui_o::shadow::binding_reader::source_id_for(
                &intent.native_session,
                &at.path,
            )
            .map_err(|e| e.to_string())?;
            let store =
                OStore::existing(Path::new(&turn.owner.runtime_root)).ok_or("no O store")?;
            let start = ResumeStart::capture(intent.operation, turn.channel_id, &source, &store)?;
            return Ok(StartIntent::Resume(intent.native_session, start));
        }
        let retired = retired_predecessor(turn).ok();
        if retired.is_some_and(|record| record.execution_nonce == intent.retired_nonce) {
            let (session, start) =
                capture(turn.channel_id, retired_predecessor(turn), intent.operation)?;
            if session != intent.native_session {
                return Err("codex resume: the ended thread is not the restarted one".into());
            }
            return Ok(StartIntent::Resume(session, start));
        }
        if let Some((context, start)) = unused_start(turn)
            && start.operation == intent.operation
        {
            if context.launch_mode != "resume"
                || context.tmux_session != turn.owner.logical_key
                || context.channel_id != Some(turn.channel_id)
                || context.expected_native_session_id.as_ref() != Some(&intent.native_session)
            {
                return Err("codex resume: unplaced launch identity changed".into());
            }
            return Ok(StartIntent::Resume(intent.native_session, start));
        }
        if intent.required {
            return Err("codex resume: the row is not the execution the restart ended".into());
        }
    }
    Ok(handed_on(turn, None)?.map_or_else(
        || after_retirement(turn, provider_root, turn.session_id),
        |(id, boundary)| StartIntent::Resume(id, boundary),
    ))
}

pub(super) fn after_stream(
    channel: u64,
    native: Option<String>,
    sessions: &Path,
) -> Result<StartIntent, String> {
    use crate::services::cluster::stream_relay::SourceFileIdentity;
    use crate::services::codex_tui::session::source_observation::{
        CodexHookSourceClaim, CodexHookSourceRejection, CodexRolloutSource,
        verify_codex_hook_source,
    };
    use crate::services::session_host::terminal_choice::handed_over_at;
    let Some(native) = native else {
        return Ok(StartIntent::Fresh);
    };
    let claim = CodexHookSourceClaim {
        session_id: &native,
        transcript_path: None,
        expected_source: CodexRolloutSource::Cli,
    };
    let found = match verify_codex_hook_source(sessions, &claim) {
        Err(CodexHookSourceRejection::NoCandidate) => return Ok(StartIntent::Fresh),
        found => found.map_err(|why| format!("codex resume: official conversation: {why:?}"))?,
    };
    let SourceFileIdentity::Unix { dev, ino } = found.identity else {
        return Err("codex resume: official conversation has no file identity".into());
    };
    let source = SourceId {
        session_id: found.session_id,
        path: found.rollout_path,
        dev,
        ino,
    };
    let runtime = crate::config::runtime_root().ok_or("no runtime root")?;
    let store = OStore::existing(&runtime).ok_or("no O store")?;
    let operation = format!("stream:{native}");
    Ok(
        match ResumeStart::capture(operation, channel, &source, &store) {
            Ok(start) => StartIntent::Resume(native, start),
            Err(why) => {
                let cursors = store.peek_cursors(channel).map_err(|e| format!("{e:?}"))?;
                let cursor = cursors.iter().find(|cursor| cursor.source == source);
                let read = cursor.map_or(0, |cursor| cursor.captured_through);
                if handed_over_at(channel, &native, &source.path, read).is_some() {
                    return Err(why);
                }
                tracing::warn!(channel, why, "official conversation is not resumable");
                StartIntent::Fresh
            }
        },
    )
}

fn unused_start(turn: &CodexHostedTurn<'_>) -> Option<(BindingContext, ResumeStart)> {
    let nonce = &retired_predecessor(turn).ok()?.execution_nonce;
    if super::hook_logged(turn.channel_id, &turn.owner.logical_key, nonce).unwrap_or(true) {
        return None;
    }
    let context = execution_context("codex", nonce).ok()?;
    let start = context.resume_start.clone()?;
    Some((context, start))
}

fn handed_on(
    turn: &CodexHostedTurn<'_>,
    operation: Option<String>,
) -> Result<Option<(String, ResumeStart)>, String> {
    let Some((context, start)) = unused_start(turn) else {
        return Ok(None);
    };
    let Some(session_id) = context.expected_native_session_id else {
        return Ok(None);
    };
    if context.launch_mode != "resume"
        || context.tmux_session != turn.owner.logical_key
        || context.channel_id != Some(turn.channel_id)
        || cleared_since(turn, context.created_at)?
    {
        return Ok(None);
    }
    let source = SourceId {
        session_id,
        path: start.path,
        dev: start.dev,
        ino: start.ino,
    };
    let store = crate::config::runtime_root().and_then(|root| OStore::existing(&root));
    let captured = store.and_then(|store| {
        let operation = operation.unwrap_or(start.operation);
        ResumeStart::capture(operation, turn.channel_id, &source, &store).ok()
    });
    Ok(captured.map(|start| (source.session_id, start)))
}

fn after_retirement(
    turn: &CodexHostedTurn<'_>,
    provider_root: &Path,
    selected: Option<&str>,
) -> StartIntent {
    use crate::services::tui_input::human_frame::history::v2::transcript_evidence::inspect_auto_clear;

    let candidate = previous(turn, provider_root);
    if let Some(prior) = &candidate
        && selected == Some(prior.source.session_id.as_str())
        && prior.present
        && matches!(
            inspect_auto_clear(&prior.source.path, std::time::SystemTime::now()),
            Ok(Some((_, _, false)))
        )
        && matches!(cleared_since(turn, prior.created_at), Ok(false))
        && let Ok(ended) = retired_predecessor(turn)
        && let Ok((id, start)) = capture(
            turn.channel_id,
            Ok(ended),
            format!("idle:{}", ended.execution_nonce),
        )
        && id == prior.source.session_id
        && start.validate(&prior.source).is_ok()
    {
        return StartIntent::Resume(id, start);
    }
    tracing::info!(
        channel = turn.channel_id,
        verified_previous = candidate.is_some(),
        "codex launches a fresh session"
    );
    candidate.map_or(StartIntent::Fresh, StartIntent::Fallback)
}

pub fn operator_codex_root(
    overlay: &crate::services::provider_auth_profile::ProviderAuthOverlay,
) -> Option<std::path::PathBuf> {
    super::codex_hosted_home(overlay).map(|home| home.join("sessions"))
}

pub(super) fn operator_resume(
    turn: &CodexHostedTurn<'_>,
    profile: &str,
    root: &std::path::Path,
    target: &crate::db::dispatched_sessions::hosted_execution::resume_plan::OperatorTarget,
) -> Result<ResumeStart, String> {
    if target.owner != turn.owner
        || target.profile != profile
        || target.provider_root != root
        || std::path::Path::new(turn.working_dir)
            .canonicalize()
            .ok()
            .as_deref()
            != Some(std::path::Path::new(&target.cwd))
    {
        return Err("Codex operator resume target does not match the launch".into());
    }
    crate::services::hosted_launch::operator_codex_start(target)
}

pub fn moved_conversation(
    record: &HostedExecution,
    operation: String,
) -> Result<Option<EffortResume>, String> {
    let (owner, nonce) = (&record.owner, &record.execution_nonce);
    let channel = owner.channel_id.parse().map_err(|_| "no channel")?;
    let native_session = if owner.provider == "claude" {
        let logged = binding_events_since(channel, 0).map_err(|error| error.to_string())?;
        let own = logged.into_iter().rev().find(|event| {
            event.tmux_session == owner.logical_key
                && event.execution_nonce.as_ref() == Some(nonce)
                && !matches!(event.new, BindingTarget::Rejected { .. })
        });
        match own.map(|event| event.new) {
            Some(BindingTarget::Source(source) | BindingTarget::Resolved { source, .. })
                if record.state != HostedState::Retired =>
            {
                source.session_id
            }
            _ => return Ok(None),
        }
    } else {
        if !super::hook_logged(channel, &owner.logical_key, nonce)? {
            return Ok(None);
        }
        match live_source(channel, record) {
            Ok((_, source)) => source.session_id,
            Err(_) if record.state == HostedState::Retired => return Ok(None),
            Err(unread) => return Err(unread),
        }
    };
    Ok(Some(EffortResume {
        original: None,
        operation,
        native_session,
        retired_nonce: nonce.clone(),
        required: true,
    }))
}

pub fn live_source(
    channel: u64,
    execution: &HostedExecution,
) -> Result<(OStore, SourceId), String> {
    let source =
        crate::services::codex_tui::execution_end::hosted::bound_source(channel, execution)?.source;
    let runtime = crate::config::runtime_root().ok_or("no runtime root")?;
    let store = OStore::existing(&runtime).ok_or("no O store")?;
    let cursors = store
        .peek_cursors(channel)
        .map_err(|error| format!("{error:?}"))?;
    let mut exact = cursors.iter().filter(|cursor| cursor.source == source);
    if !exact.next().is_some_and(|cursor| !cursor.retired) || exact.next().is_some() {
        return Err("execution has no unique live cursor for its settled native source".into());
    }
    Ok((store, source))
}

fn retired_predecessor<'a>(turn: &CodexHostedTurn<'a>) -> Result<&'a HostedExecution, String> {
    match turn.row {
        Some(HostedRecord::Known(retired))
            if retired.state == HostedState::Retired && retired.owner == turn.owner =>
        {
            Ok(retired)
        }
        _ => Err("no retired predecessor of this owner".into()),
    }
}

pub fn capture(
    channel: u64,
    ended: Result<&HostedExecution, String>,
    operation: String,
) -> Result<(String, ResumeStart), String> {
    let (store, source) = live_source(channel, ended?)?;
    let start = ResumeStart::capture(operation, channel, &source, &store)?;
    Ok((source.session_id, start))
}

pub(super) struct Previous {
    created_at: DateTime<Utc>,
    source: SourceId,
    present: bool,
}

impl Previous {
    pub(super) fn recheck(
        self,
        turn: &CodexHostedTurn<'_>,
        observed: &HostedRecord,
        prepared: &crate::services::tui_prompt_dedupe::binding_context::BindingContext,
    ) -> Option<(String, Option<PathBuf>)> {
        if turn.row != Some(observed) {
            return None;
        }
        let current = previous(turn, prepared.provider_root.as_deref()?)?;
        if self.source != current.source {
            return None;
        }
        let path = (self.present && current.present).then_some(current.source.path);
        Some((current.source.session_id, path))
    }
}

fn previous(turn: &CodexHostedTurn<'_>, provider_root: &Path) -> Option<Previous> {
    use crate::services::codex_tui::execution_end::{hosted::bound_source, identity};
    use crate::services::session_host::current_tmux_owner_marker;
    use crate::services::tui_prompt_dedupe::binding_context::stable_host_identity;

    let retired = retired_predecessor(turn).ok()?;
    let source = bound_source(turn.channel_id, retired).ok()?.source;
    let context = execution_context("codex", &retired.execution_nonce).ok()?;
    let host = stable_host_identity()?;
    let root = provider_root.canonicalize().ok()?;
    if context.channel_id != Some(turn.channel_id)
        || context.tmux_session != turn.owner.logical_key
        || context.owner_runtime_root != turn.owner.runtime_root
        || context.owner_runtime_root != current_tmux_owner_marker()
        || host != turn.owner.owner_node
        || context.host.as_deref() != Some(host.as_str())
        || context.provider_root.as_deref()?.canonicalize().ok()? != root
        || !source.path.starts_with(&root)
        || crate::config::test_instance::environment::validate_path(&source.path).is_err()
    {
        return None;
    }

    let present = match std::fs::symlink_metadata(&source.path) {
        Ok(_) => {
            if identity::verify_source_for(&context, &source, None).ok()? != root {
                return None;
            }
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match (
                context.launch_mode.as_str(),
                context.expected_native_session_id.as_deref(),
            ) {
                ("fresh", None) if context.codex_hosted_source() => (),
                ("resume", Some(id)) if id == source.session_id => (),
                _ => return None,
            }
            let relative = source.path.strip_prefix(&root).ok()?;
            if relative
                .components()
                .any(|part| !matches!(part, std::path::Component::Normal(_)))
            {
                return None;
            }
            let parent = source.path.parent()?.ancestors().find(|path| {
                !std::fs::symlink_metadata(path)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
            })?;
            let native_id = uuid::Uuid::parse_str(&source.session_id).ok()?;
            let name = source.path.file_name()?.to_str()?;
            if !parent.starts_with(&root)
                || parent.canonicalize().ok()? != parent
                || native_id.hyphenated().to_string() != source.session_id
                || !name.starts_with("rollout-")
                || !name.ends_with(&format!("-{native_id}.jsonl"))
            {
                return None;
            }
            false
        }
        Err(_) => return None,
    };
    Some(Previous {
        created_at: context.created_at,
        source,
        present,
    })
}
