use super::*;
use crate::services::session_host::surface_policy::{Relation, relation};
use crate::services::tui_prompt_dedupe::{
    self as dedupe,
    binding_context::{SpawnNonceMarker, observe_spawn_nonce_marker},
    binding_events::{self as events, CauseSource, Proposal},
};

pub(super) struct ChildReservation {
    channel: u64,
    parent: u64,
    pool: PgPool,
    owner: HostedOwner,
    endpoint: HerdrLaunchEndpoint,
    runtime: Handle,
    cwd: PathBuf,
}

impl ChildReservation {
    pub(super) fn for_turn(
        turn: &HerdrTurn<'_>,
        attached: &Attached,
    ) -> Result<Option<Self>, String> {
        if attached.bound || attached.awaiting_clear || attached.resumed {
            return Ok(None);
        }
        let inherited = matches!(relation(turn.channel_id), Relation::Child { .. })
            && !crate::config::session_hosts::has_herdr_endpoint(turn.channel_id);
        let parent = match execution_context("claude", &attached.nonce) {
            Ok(context) => context.claude_thread_writer_parent(),
            Err(error) if inherited => return Err(error),
            Err(_) => None,
        };
        let Some(parent) = parent else {
            if inherited {
                return Err("missing fresh child policy".into());
            }
            return Ok(None);
        };
        Ok(Some(Self {
            channel: turn.channel_id,
            parent,
            pool: turn.pool.clone(),
            owner: turn.owner.clone(),
            endpoint: turn.endpoint.clone(),
            cwd: PathBuf::from(turn.working_dir),
            runtime: Handle::try_current().map_err(|e| e.to_string())?,
        }))
    }

    pub(super) fn reserve(&self, attached: &Attached) -> Result<(), String> {
        let nonce = &attached.nonce;
        not_held(nonce)?;
        let HostedLookup::Found(row) = self.runtime.block_on(load(&self.pool, &self.owner)) else {
            return Err("child execution unreadable before input".into());
        };
        let HostedRecord::Known(record) = row.record else {
            return Err("pending child execution missing".into());
        };
        if record.owner != self.owner
            || record.execution_nonce != *nonce
            || record.state != HostedState::Pending
            || physical(&record) != attached.physical
            || record.location.as_ref().is_none_or(|at| {
                at.host != "herdr"
                    || at.execution_node != self.endpoint.execution_node
                    || at.endpoint_config_key != self.endpoint.config_key
                    || at.socket_addr != self.endpoint.socket_addr
                    || at.named_session != self.endpoint.herdr_session
            })
            || record.expected.as_ref().is_none_or(|expected| {
                expected.binding_provider != "claude" || expected.binding_nonce != *nonce
            })
        {
            return Err("pending child execution changed".into());
        }
        let logical = &self.owner.logical_key;
        crate::services::tui_o::cutover::claude_thread::reserve_herdr_child(
            self.channel,
            self.parent,
            logical,
            || {
                let context = execution_context("claude", nonce)?;
                let home = context.provider_root.as_deref().and_then(Path::parent);
                let native = &attached.session_id;
                if self.owner.provider != "claude"
                    || self.owner.channel_id != self.channel.to_string()
                    || relation(self.channel)
                        != (Relation::Child {
                            parent: self.parent,
                        })
                    || context.channel_id != Some(self.channel)
                    || context.tmux_session != *logical
                    || context.claude_thread_writer_parent() != Some(self.parent)
                    || context.owner_runtime_root != session_host::current_tmux_owner_marker()
                    || context.expected_native_session_id.as_ref() != Some(native)
                    || claude_transcript_path(&self.cwd, native, home)? != attached.transcript
                    || session_host::execution_closing(nonce)
                    || !matches!(observe_spawn_nonce_marker(logical), SpawnNonceMarker::Known(current) if current == *nonce)
                    || !matches!(dedupe::herdr_listing(logical), Some((current, true)) if current == *nonce)
                {
                    return Err("child source changed before input".into());
                }
                let path = attached
                    .transcript
                    .to_str()
                    .ok_or("non-UTF8 child transcript")?;
                events::record_pending(&Proposal {
                    channel_id: self.channel,
                    provider: "claude",
                    tmux_session: logical,
                    session_id: Some(native),
                    path,
                    replaced: None,
                    cause: CauseSource::Launch,
                    hook: None,
                })
                .map_err(|error| error.to_string())?;
                let log = events::log_path(self.channel)
                    .map_err(|e| e.to_string())?
                    .ok_or("no child binding log")?;
                let records = events::records_strict_at(&log)
                    .map_err(|e| e.to_string())?
                    .map_err(|_| "corrupt child binding log")?;
                if !records.last().is_some_and(|event| {
                    event.channel_id == self.channel
                        && event.provider == "claude"
                        && event.tmux_session == *logical
                        && event.execution_nonce.as_ref() == Some(nonce)
                        && matches!(&event.new, BindingTarget::Pending {
                        payload_session_id, payload_transcript_path: Some(actual),
                    } if payload_session_id == native && actual == path)
                }) {
                    return Err("child pending reservation did not match".into());
                }
                Ok(())
            },
        )
    }
}

pub(in crate::services::claude::herdr_turn) fn is_child(channel: u64, nonce: &str) -> bool {
    matches!(
        session_host::thread_host::parent_policy(channel),
        session_host::thread_host::PolicyHost::Herdr {
            via_parent: Some(_),
            ..
        }
    ) || execution_context("claude", nonce)
        .is_ok_and(|context| context.claude_thread_writer_parent().is_some())
}

pub(in crate::services::claude::herdr_turn) fn first_record(
    path: &Path,
    native: &str,
    identity: Option<(u64, u64)>,
) -> bool {
    use crate::services::claude_tui::source_verify::{
        FirstRecord, OpenedTranscript, observe_transcript,
    };
    matches!(observe_transcript(path),
        Ok(OpenedTranscript::Opened { file: SourceFileIdentity::Unix {dev, ino}, first: FirstRecord::Session(session) })
            if session == native && identity.is_none_or(|id| id == (dev, ino)))
}

pub(in crate::services::claude::herdr_turn) fn can_bind(
    turn: &HerdrTurn<'_>,
    nonce: &str,
    source: &crate::services::tui_o::shadow::SourceId,
) -> bool {
    !is_child(turn.channel_id, nonce)
        || execution_context("claude", nonce).is_ok_and(|context| {
            context.channel_id == Some(turn.channel_id)
                && context.tmux_session == turn.owner.logical_key
                && context.expected_native_session_id.as_ref() == Some(&source.session_id)
                && context.claude_thread_writer_parent().is_some()
                && first_record(
                    &source.path,
                    &source.session_id,
                    Some((source.dev, source.ino)),
                )
        })
}
