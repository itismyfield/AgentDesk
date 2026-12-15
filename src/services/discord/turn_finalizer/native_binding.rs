//! O refines cold source tickets using pre-key custody and that execution's immutable binding.
use super::*;
use crate::services::claude_tui::source_verify::{
    Observation as FileObservation, PinJudgment, is_top_level_transcript, judge_pin,
    observe_transcript,
};
use crate::services::discord::SharedData;
use crate::services::provider::ProviderKind;
use crate::services::tui_input::human_frame::history::v2::native::Ticket;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::writer::binding::{BindingEvent, ChannelBindingLog};
use crate::services::tui_prompt_dedupe::{self as dedupe, binding_context};
use crate::services::turn_orchestrator::PreKeyPin;
use crate::services::{session_host, tui_input::human_frame::history::v2::Source};
use serenity::model::id::ChannelId;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;

async fn pin_source(
    shared: &Arc<SharedData>,
    namespace: &str,
    ticket: &Ticket,
) -> Result<(), String> {
    if ticket.source.is_some() {
        return Ok(());
    }
    if namespace != format!("claude/{}", shared.token_hash)
        || ticket.key["attempt"]["provider"] != "claude"
    {
        return Err("cold source domain changed".into());
    }
    let events = ChannelBindingLog::new(ticket.channel_id, ShadowProvider::Claude)
        .binding_history(ticket.channel_id)?;
    let target = &ticket.key["attempt"]["target"];
    let event = events
        .iter()
        .rev()
        .find(|e| {
            e.tmux_session == target["owner"] && matches!(e.record, BindingRecord::Bound { .. })
        })
        .ok_or("cold source binding not recorded")?;
    if event.execution_nonce != target["execution_nonce"] {
        return Err("cold source execution changed".into());
    }
    let (session, path) = match &event.record {
        BindingRecord::Bound {
            new:
                BindingTarget::Pending {
                    payload_session_id,
                    payload_transcript_path,
                },
            ..
        } => (payload_session_id.clone(), payload_transcript_path.clone()),
        BindingRecord::Bound {
            new: BindingTarget::Source(source),
            ..
        } => (source.session_id.clone(), source.path.clone()),
        _ => return Err("cold source binding unavailable".into()),
    };
    let context = binding_context::execution_context("claude", &event.execution_nonce)?;
    if context.tmux_session != event.tmux_session
        || context.channel_id != Some(ticket.channel_id)
        || !context
            .provider_root
            .as_ref()
            .is_some_and(|root| is_top_level_transcript(root, &path, &session))
    {
        return Err("cold source launch path changed".into());
    }
    let expected = &ticket.key["attempt"]["source"];
    if expected["kind"] != "pre_source"
        || expected["expected_session_id"]
            .as_str()
            .is_some_and(|s| s != session)
        || expected["expected_transcript"]
            .as_str()
            .is_some_and(|s| std::path::Path::new(s) != path)
    {
        return Err("cold source expectation changed".into());
    }
    let (offset, file) = boundary(&path)?;
    if let Some([dev, ino]) = file.filter(|_| offset != 0) {
        verify_source(&SourceId {
            session_id: session.clone(),
            path: path.clone(),
            dev,
            ino,
        })?;
    }
    let pin = PreKeyPin {
        binding_seq: event.seq,
        session_id: session,
        transcript: path,
        offset,
        file,
        owner_root: context.owner_runtime_root,
    };
    let mailbox = shared.mailbox(ChannelId::new(ticket.channel_id));
    let ticket = ticket.clone();
    mailbox
        .v2_request(move |slot| {
            slot.as_mut()
                .ok_or("cold source owner missing")?
                .pin_source(ticket, pin)
        })
        .await
}

pub(in crate::services::discord) async fn pin_channel_source(
    shared: &Arc<SharedData>,
    namespace: &str,
    ticket: &Ticket,
    owner: &crate::services::discord::turn_finalizer::native_effects::ChannelOwner,
) -> Result<(), String> {
    let id = channel_attempt(namespace, ticket)?;
    if owner
        .lock()
        .await
        .native_ticket(&id)
        .as_ref()
        .is_none_or(|known| known.key != ticket.key)
    {
        return Err("native live original changed".into());
    }
    let Some(source) = ticket.source.as_ref() else {
        pin_source(shared, namespace, ticket).await?;
        let bindings = ChannelBindingLog::new(ticket.channel_id, ShadowProvider::Claude);
        return bind_channel_pending(shared, &bindings, &id, ticket, true).await;
    };
    if source.provider != "claude" || namespace != format!("claude/{}", shared.token_hash) {
        return Err("native source domain changed".into());
    }
    source.validate(&ticket.key)?;
    let binding = ChannelBindingLog::new(ticket.channel_id, ShadowProvider::Claude);
    let events = binding.binding_history(ticket.channel_id)?;
    let target = &ticket.key["attempt"]["target"];
    let selected = events
        .iter()
        .rev()
        .find(|event| {
            target["owner"] == event.tmux_session
                && matches!(event.record, BindingRecord::Bound { .. })
        })
        .ok_or("native live source binding not recorded")?;
    let context = binding_context::execution_context("claude", &selected.execution_nonce)?;
    if context.channel_id != Some(ticket.channel_id)
        || context.tmux_session != selected.tmux_session
        || !context.provider_root.as_ref().is_some_and(|root| {
            is_top_level_transcript(root, &source.transcript, &source.session_id)
        })
    {
        return Err("native live source authority changed".into());
    }
    let pin = PreKeyPin {
        binding_seq: selected.seq,
        session_id: source.session_id.clone(),
        transcript: source.transcript.clone(),
        offset: source.offset,
        file: Some(source.file),
        owner_root: context.owner_runtime_root,
    };
    let verified = bound_source(&events, ticket, &pin)?;
    verify_source(&verified)?;
    shared
        .restart
        .native_channel_owners
        .get()
        .ok_or("native channel owner inactive")?
        .bind_source(ticket.channel_id, &id, source.clone(), pin.binding_seq)
        .await
}

pub(in crate::services::discord::turn_finalizer) fn channel_attempt(
    namespace: &str,
    ticket: &Ticket,
) -> Result<crate::services::turn_orchestrator::native_settlement::AttemptId, String> {
    let key = ticket.key["attempt"]["nonce"]
        .as_str()
        .filter(|nonce| !nonce.is_empty())
        .ok_or("native source attempt missing")?;
    Ok(
        crate::services::turn_orchestrator::native_settlement::AttemptId {
            namespace: namespace.to_owned(),
            key: key.to_owned(),
        },
    )
}

pub(in crate::services::discord::turn_finalizer) async fn bind_channel_pending(
    shared: &Arc<SharedData>,
    bindings: &dyn BindingEvents,
    id: &crate::services::turn_orchestrator::native_settlement::AttemptId,
    ticket: &Ticket,
    before_key: bool,
) -> Result<(), String> {
    let channel = ticket.channel_id;
    let id_channel = ChannelId::new(channel);
    let mailbox = shared.mailbox(id_channel);
    let persistence = crate::services::discord::queue_dispatch::persistence_context(
        shared,
        &ProviderKind::Claude,
        id_channel,
    );
    mailbox.v2_ensure_channel(&persistence, id_channel).await?;
    let wanted = ticket.clone();
    let Some(intent) = mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("native original queue not adopted")?;
            owner.recover()?;
            owner.source_binding(&wanted)
        })
        .await?
    else {
        return Ok(());
    };
    let owners = shared
        .restart
        .native_channel_owners
        .get()
        .ok_or("native channel owner inactive")?;
    let owner = owners
        .existing(channel)
        .await?
        .ok_or("native source owner missing")?;
    let committed = {
        let store = owner.lock().await;
        let current = store.native_ticket(id).ok_or("native original missing")?;
        let attempt = store
            .settlement()
            .attempt(id)
            .ok_or("native source attempt missing")?;
        let mut exact = intent.ticket.clone();
        exact.source = intent.selected.clone();
        match (current.source.as_ref(), attempt.phase.source()) {
            (None, None) if current == intent.ticket => None,
            (Some(source), Some(handle))
                if current == exact
                    && handle.owner == channel
                    && handle.ordinal == intent.pin.binding_seq
                    && handle.generation
                        == intent
                            .ticket
                            .owning_episode
                            .as_ref()
                            .map_or(attempt.ticket.generation, |episode| episode.generation)
                    && handle.range[0] == source.offset
                    && handle.source.ino == source.file[1]
                    && source.transcript.to_str() == Some(handle.source.path.as_str()) =>
            {
                Some(source.clone())
            }
            _ => return Err("native source acknowledgement differs from committed binding".into()),
        }
    };
    let source = if let Some(source) = committed {
        source
    } else {
        if before_key && intent.pin.file.is_none() {
            return Ok(());
        }
        resolve_pending(channel, bindings, &intent.ticket, &intent.pin)?;
        let events = bindings.binding_events_since(channel, 0)?;
        let verified = bound_source(&events, &intent.ticket, &intent.pin)?;
        verify_source(&verified)?;
        let source = Source {
            target: intent.ticket.key["attempt"]["target"].clone(),
            provider: "claude".into(),
            session_id: verified.session_id,
            transcript: verified.path,
            file: [verified.dev, verified.ino],
            offset: intent.pin.offset,
            binding_watermark: intent.ticket.key["attempt"]["source"]["binding_watermark"]
                .as_str()
                .map(str::to_owned),
        };
        let (selected, wanted) = (source.clone(), intent.ticket.clone());
        mailbox
            .v2_request(move |slot| {
                slot.as_mut()
                    .ok_or("native original queue not adopted")?
                    .select_source(&wanted, &selected)
            })
            .await?;
        owners
            .bind_source(channel, id, source.clone(), intent.pin.binding_seq)
            .await?;
        source
    };
    let wanted = intent.ticket;
    mailbox
        .v2_request(move |slot| {
            slot.as_mut()
                .ok_or("native original queue not adopted")?
                .ack_source(&wanted, Some(&source))
        })
        .await
}

fn boundary(path: &std::path::Path) -> Result<(u64, Option<[u64; 2]>), String> {
    use std::os::unix::fs::MetadataExt;
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((0, None)),
        Err(e) => return Err(format!("cold source boundary unreadable: {e}")),
    };
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("cold source is not a regular file".into());
    }
    if meta.len() != 0 {
        file.seek(SeekFrom::Start(meta.len() - 1))
            .map_err(|e| e.to_string())?;
        let mut byte = [0];
        file.read_exact(&mut byte).map_err(|e| e.to_string())?;
        if byte != [b'\n'] {
            return Err("cold source has an incomplete pre-key record".into());
        }
    }
    if file.metadata().map_err(|e| e.to_string())?.len() != meta.len() {
        return Err("cold source boundary moved".into());
    }
    Ok((meta.len(), Some([meta.dev(), meta.ino()])))
}

pub(in crate::services::discord::turn_finalizer) fn resolve_pending(
    channel: u64,
    bindings: &dyn BindingEvents,
    ticket: &Ticket,
    pin: &PreKeyPin,
) -> Result<(), String> {
    let events = bindings.binding_events_since(channel, 0)?;
    if bound_source(&events, ticket, pin).is_ok() {
        return Ok(());
    }
    let target = &ticket.key["attempt"]["target"];
    let logical = target["owner"].as_str().ok_or("cold source owner absent")?;
    let nonce = target["execution_nonce"]
        .as_str()
        .ok_or("cold source nonce absent")?;
    session_host::with_tmux_source_authority(logical, |authority| {
        if binding_context::observe_spawn_nonce_marker(logical)
            != binding_context::SpawnNonceMarker::Known(nonce.into())
        {
            return Err("cold pending execution superseded".into());
        }
        let context = binding_context::execution_context("claude", nonce)?;
        if context.owner_runtime_root != pin.owner_root
            || context.tmux_session != logical
            || context.channel_id != Some(channel)
            || !context
                .provider_root
                .as_ref()
                .is_some_and(|r| is_top_level_transcript(r, &pin.transcript, &pin.session_id))
        {
            return Err("cold pending launch authority changed".into());
        }
        let events = bindings.binding_events_since(channel, 0)?;
        let pending = events
            .iter()
            .find(|e| e.seq == pin.binding_seq)
            .ok_or("cold pending event missing")?;
        if pending.execution_nonce != nonce || pending.tmux_session != logical
                || events.iter().any(|e| e.tmux_session == logical && e.seq > pin.binding_seq && !matches!(e.record, BindingRecord::Resolved { resolves_seq, .. } if resolves_seq == pin.binding_seq))
                || !matches!(&pending.record, BindingRecord::Bound { new: BindingTarget::Pending { payload_session_id, payload_transcript_path }, .. } if *payload_session_id == pin.session_id && *payload_transcript_path == pin.transcript) {
                return Err("cold pending binding moved".into());
            }
        let opened = observe_transcript(&pin.transcript);
        let prior = pin.file.map(|file| dedupe::binding_events::SourceId {
            session_id: pin.session_id.clone(),
            path: pin.transcript.clone(),
            dev: file[0],
            ino: file[1],
        });
        let PinJudgment::Verified(source) = judge_pin(
            prior.as_ref(),
            Some(pending.committed_at),
            &pin.session_id,
            &pin.transcript,
            FileObservation::Opened(opened.as_ref()),
        ) else {
            return Err("cold pending exact transcript not verified".into());
        };
        let binding = dedupe::TuiRuntimeBinding {
            runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
            output_path: pin.transcript.display().to_string(),
            session_id: Some(pin.session_id.clone()),
            last_offset: pin.offset,
            relay_output_path: None,
            input_fifo_path: None,
            relay_last_offset: None,
        };
        let published = dedupe::pane_registration::register_claude_pane_under_source_authority(
            authority,
            channel,
            binding,
            dedupe::Record::Exact(source),
        );
        if !published.is_some_and(dedupe::Persisted::published) {
            return Err("cold pending publication unconfirmed".into());
        }
        Ok(())
    })
}

pub(in crate::services::discord::turn_finalizer) fn verify_source(
    source: &SourceId,
) -> Result<(), String> {
    let opened = observe_transcript(&source.path);
    match judge_pin(
        Some(source),
        None,
        &source.session_id,
        &source.path,
        FileObservation::Opened(opened.as_ref()),
    ) {
        PinJudgment::Verified(checked) if checked == *source => Ok(()),
        _ => Err("cold source exact transcript not verified".into()),
    }
}

pub(in crate::services::discord::turn_finalizer) fn bound_source(
    events: &[BindingEvent],
    ticket: &Ticket,
    pin: &PreKeyPin,
) -> Result<SourceId, String> {
    let target = &ticket.key["attempt"]["target"];
    let bound = events
        .iter()
        .find(|e| e.seq == pin.binding_seq)
        .ok_or("cold source event missing")?;
    if bound.channel_id != ticket.channel_id
        || bound.provider != ShadowProvider::Claude
        || target["owner"] != bound.tmux_session
        || target["execution_nonce"] != bound.execution_nonce
    {
        return Err("cold source binding lineage changed".into());
    }
    let source = match &bound.record {
        BindingRecord::Bound {
            new: BindingTarget::Source(source),
            ..
        } => Some(source),
        BindingRecord::Bound {
            new:
                BindingTarget::Pending {
                    payload_session_id,
                    payload_transcript_path,
                },
            ..
        } if *payload_session_id == pin.session_id
            && *payload_transcript_path == pin.transcript =>
        {
            events.iter().find_map(|e| match &e.record {
                BindingRecord::Resolved {
                    resolves_seq,
                    source,
                } if *resolves_seq == bound.seq
                    && e.channel_id == bound.channel_id
                    && e.provider == bound.provider
                    && e.tmux_session == bound.tmux_session
                    && e.execution_nonce == bound.execution_nonce =>
                {
                    Some(source)
                }
                _ => None,
            })
        }
        _ => None,
    }
    .ok_or("cold source still pending")?;
    if source.session_id != pin.session_id
        || source.path != pin.transcript
        || pin.file.is_some_and(|f| f != [source.dev, source.ino])
    {
        return Err("cold source physical identity changed".into());
    }
    Ok(source.clone())
}

#[cfg(any(test, feature = "test-support"))]
#[path = "native_binding_hook_test_support.rs"]
mod hook_test_support;
#[cfg(test)]
#[path = "native_binding_tests.rs"]
mod tests;
#[cfg(any(test, feature = "test-support"))]
pub use hook_test_support::BindingRoot;
