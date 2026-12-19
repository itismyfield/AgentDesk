use std::cell::RefCell;
use std::path::{Path, PathBuf};

use super::CodexHerdrTurn;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedRecord, HostedState,
};
use crate::services::tui_o::store::OStore;
use crate::services::tui_prompt_dedupe::binding_context::ResumeStart;
use crate::services::tui_prompt_dedupe::binding_events::SourceId;

thread_local! {
    static OPERATION: RefCell<Option<String>> = const { RefCell::new(None) };
}

struct Restored(Option<String>);
impl Drop for Restored {
    fn drop(&mut self) {
        OPERATION.with(|slot| *slot.borrow_mut() = self.0.take());
    }
}

/// Runs `turn` on this thread as the greeting of restart `operation`; `None` changes nothing.
pub fn scope<R>(operation: Option<String>, turn: impl FnOnce() -> R) -> R {
    let Some(operation) = operation else {
        return turn();
    };
    let _restored = Restored(OPERATION.with(|slot| slot.borrow_mut().replace(operation)));
    turn()
}

/// The thread an effort restart ended with execution `retired_nonce`, which the next launch from
/// that retired row resumes. `required`: a continuation waits for it and runs nowhere else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffortResume {
    pub operation: String,
    pub native_session: String,
    pub retired_nonce: String,
    pub required: bool,
}

pub(super) enum StartIntent {
    Fresh,
    Resume(String, ResumeStart),
    Fallback(Previous),
}

pub(super) fn settings_resume(
    channel: u64,
    record: &HostedExecution,
    root: &Path,
) -> Result<StartIntent, String> {
    let (store, source) = live_source(channel, record)?;
    if !source
        .path
        .starts_with(root.canonicalize().map_err(|error| error.to_string())?)
    {
        return Err("Codex settings changed across provider homes".into());
    }
    let start = ResumeStart::capture_proven(
        record.execution_nonce.clone(),
        channel,
        &source,
        &store,
        false,
    )?;
    Ok(StartIntent::Resume(source.session_id, start))
}

pub(super) fn resume_of(
    turn: &CodexHerdrTurn<'_>,
    effort: Option<EffortResume>,
    provider_root: &Path,
) -> Result<StartIntent, String> {
    if let Some(operation) = OPERATION.with(|slot| slot.borrow().clone()) {
        return Ok(match capture(turn, operation) {
            Ok((id, boundary)) => StartIntent::Resume(id, boundary),
            Err(_) => {
                let candidate = previous(turn, provider_root);
                let channel = turn.channel_id;
                tracing::info!(
                    channel,
                    verified_previous = candidate.is_some(),
                    "codex restart greeting launches a fresh session"
                );
                match candidate {
                    Some(candidate) => StartIntent::Fallback(candidate),
                    None => StartIntent::Fresh,
                }
            }
        });
    }
    let Some(effort) = effort else {
        return Ok(StartIntent::Fresh);
    };
    // Once another execution holds the row, the restart's resume is spent.
    let ours = matches!(turn.row, Some(HostedRecord::Known(record))
        if record.state == HostedState::Retired && record.owner == turn.owner
            && record.execution_nonce == effort.retired_nonce);
    if !ours {
        return match effort.required {
            true => {
                Err("codex effort resume: the row is not the execution the restart ended".into())
            }
            false => Ok(StartIntent::Fresh),
        };
    }
    let (session, start) = capture(turn, effort.operation)?;
    if session != effort.native_session {
        return Err("codex effort resume: the ended thread is not the restarted one".into());
    }
    Ok(StartIntent::Resume(session, start))
}

pub fn operator_codex_root(
    overlay: &crate::services::provider_auth_profile::ProviderAuthOverlay,
) -> Option<std::path::PathBuf> {
    super::codex_herdr_home(overlay).map(|home| home.join("sessions"))
}

pub(super) fn operator_resume(
    turn: &CodexHerdrTurn<'_>,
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
    crate::services::herdr_launch::operator_codex_start(target)
}

/// The live O cursor of the exact execution, while older sources can still be draining.
pub fn live_source(
    channel: u64,
    execution: &HostedExecution,
) -> Result<(OStore, SourceId), String> {
    let source =
        crate::services::codex_tui::execution_end::herdr::bound_source(channel, execution)?.source;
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

fn retired_predecessor<'a>(turn: &CodexHerdrTurn<'a>) -> Result<&'a HostedExecution, String> {
    match turn.row {
        Some(HostedRecord::Known(retired))
            if retired.state == HostedState::Retired && retired.owner == turn.owner =>
        {
            Ok(retired)
        }
        _ => Err("no retired predecessor of this owner".into()),
    }
}

/// The settled source's captured EOF is the ended predecessor's resume boundary.
fn capture(turn: &CodexHerdrTurn<'_>, operation: String) -> Result<(String, ResumeStart), String> {
    let (store, source) = live_source(turn.channel_id, retired_predecessor(turn)?)?;
    let start = ResumeStart::capture(operation, turn.channel_id, &source, &store)?;
    Ok((source.session_id, start))
}

pub(super) struct Previous {
    source: SourceId,
    present: bool,
}

impl Previous {
    pub(super) fn recheck(
        self,
        turn: &CodexHerdrTurn<'_>,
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

fn previous(turn: &CodexHerdrTurn<'_>, provider_root: &Path) -> Option<Previous> {
    use crate::services::codex_tui::execution_end::{herdr::bound_source, identity};
    use crate::services::session_host::current_tmux_owner_marker;
    use crate::services::tui_prompt_dedupe::binding_context::{
        execution_context, stable_host_identity,
    };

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
                ("fresh", None) if context.codex_herdr_source() => (),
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
    Some(Previous { source, present })
}
