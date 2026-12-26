use super::*;
use crate::db::dispatched_sessions::hosted_execution::resume_plan::OperatorTarget;
use crate::services::cluster::stream_relay::SourceFileIdentity;
use crate::services::codex_tui::session::source_observation::{
    CodexHookSourceClaim, CodexRolloutSource, verify_codex_hook_source,
};
use crate::services::tui_prompt_dedupe::binding_context::ResumeStart;
use crate::services::tui_prompt_dedupe::binding_events::SourceId;

pub(super) fn prepare(
    owner: &HostedOwner,
    observed: &HostedObservation,
    resume: bool,
    native: Option<&str>,
    provider_root: Option<&Path>,
    start: Option<&ResumeStart>,
    operator: Option<&OperatorTarget>,
) -> Result<Option<ResumeStart>, String> {
    if owner.provider != "codex" {
        return if start.is_none() {
            Ok(None)
        } else {
            Err("restart boundary requires Codex".into())
        };
    }
    if !resume && start.is_none() {
        return Ok(None);
    }
    let start = start
        .filter(|_| resume)
        .ok_or("Codex resume requires explicit restart intent")?;
    let native = native.ok_or("Codex restart has no native session")?;
    let channel = owner.channel_id.parse::<u64>().map_err(|e| e.to_string())?;
    let registered = crate::services::session_host::terminal_choice::registration(channel)
        .is_some_and(|intent| {
            intent.native_session == native
                && intent.operation == start.operation
                && observed.record == HostedRecord::Legacy
        });
    if !registered
        && !matches!(&observed.record, HostedRecord::Known(record) if record.state == HostedState::Retired && record.owner == *owner)
    {
        return Err("Codex restart requires its confirmed retired predecessor".into());
    }
    let root = provider_root.ok_or("Codex restart has no provider root")?;
    if let Some(operator) = operator {
        if operator.owner != *owner
            || operator.source.session_id != native
            || operator.provider_root != root
        {
            return Err("Codex operator resume identity differs before Pending".into());
        }
        let measured = operator_codex_start(operator)?;
        if measured != *start {
            return Err("Codex operator resume boundary changed before Pending".into());
        }
        return Ok(Some(measured));
    }
    let verified = verify_codex_hook_source(
        root,
        &CodexHookSourceClaim {
            session_id: native,
            transcript_path: Some(&start.path),
            expected_source: CodexRolloutSource::Cli,
        },
    )
    .map_err(|error| format!("Codex restart source: {error:?}"))?;
    let SourceFileIdentity::Unix { dev, ino } = verified.identity else {
        return Err("Codex restart source has no file identity".into());
    };
    let source = SourceId {
        session_id: verified.session_id,
        path: verified.rollout_path,
        dev,
        ino,
    };
    start.validate(&source)?;
    let runtime = crate::config::runtime_root().ok_or("Codex restart has no runtime root")?;
    let store = crate::services::tui_o::store::OStore::existing(&runtime)
        .ok_or("Codex restart has no O store")?;
    let measured = ResumeStart::capture(start.operation.clone(), channel, &source, &store)?;
    if measured != *start {
        return Err("Codex restart boundary changed before Pending".into());
    }
    Ok(Some(measured))
}

pub fn operator_codex_start(target: &OperatorTarget) -> Result<ResumeStart, String> {
    use crate::services::codex_tui::session::prove_codex_rollout_by_session_id;
    use crate::services::tui_o::store::{OStore, codex_end, spool::source_key};
    let proof = &target.source;
    let root = &target.provider_root;
    let channel = target
        .owner
        .channel_id
        .parse::<u64>()
        .map_err(|e| e.to_string())?;
    let found =
        prove_codex_rollout_by_session_id(Some(&proof.session_id), Some(&target.cwd), Some(root))
            .map_err(|_| "Codex operator resume needs one exact rollout in that worktree")?;
    let verified = verify_codex_hook_source(
        root,
        &CodexHookSourceClaim {
            session_id: &proof.session_id,
            transcript_path: Some(&found),
            expected_source: CodexRolloutSource::Cli,
        },
    )
    .map_err(|error| format!("Codex operator resume rollout: {error:?}"))?;
    let SourceFileIdentity::Unix { dev, ino } = verified.identity else {
        return Err("Codex operator resume has no rollout identity".into());
    };
    let source = SourceId {
        session_id: verified.session_id,
        path: verified.rollout_path,
        dev,
        ino,
    };
    if source.path != proof.path || (source.dev, source.ino) != (proof.dev, proof.ino) {
        return Err("Codex operator resume source changed".into());
    }
    let runtime = std::path::Path::new(&target.owner.runtime_root);
    let store = OStore::existing(runtime).ok_or("Codex operator resume has no O store")?;
    let cursors = store
        .peek_cursors(channel)
        .map_err(|error| format!("{error:?}"))?;
    let cursor = cursors
        .iter()
        .find(|cursor| cursor.source == source)
        .ok_or("Codex operator resume is not an O source")?;
    let historical = proof.binding_nonce != target.predecessor || cursor.retired;
    if historical {
        let rotation = store
            .peek_rotation(channel)
            .map_err(|error| format!("{error:?}"))?;
        let drained = rotation
            .successors
            .get(&source_key(&source))
            .is_some_and(|next| {
                next.proof.is_some()
                    && next.drain_to == Some(cursor.captured_through)
                    && next.tmux_session.as_deref() == Some(&target.owner.logical_key)
            });
        let ended = if drained {
            true
        } else {
            codex_end::read_durable(runtime, channel)?
                .iter()
                .any(|end| {
                    end.source == source
                        && end.execution_nonce == proof.binding_nonce
                        && end.binding_seq == proof.binding_seq
                        && end.tmux_session == target.owner.logical_key
                        && end.owner_runtime_root == target.owner.runtime_root
                        && end.provider_root == target.provider_root
                })
        };
        if !ended {
            return Err("Codex operator resume has no confirmed historical end".into());
        }
    }
    ResumeStart::capture_proven(
        format!(
            "operator-resume:{}:{}",
            target.predecessor, proof.binding_seq
        ),
        channel,
        &source,
        &store,
        historical,
    )
}
