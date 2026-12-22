//! O refines cold source tickets using pre-key custody and that execution's immutable binding.
use super::*;
use crate::domain::provider::ProviderKind;
use crate::services::claude_tui::source_verify::{
    Observation as FileObservation, PinJudgment, is_top_level_transcript, judge_pin,
    observe_transcript,
};
use crate::services::discord::native_owners::ChannelOwner;
use crate::services::discord::queue_io::input_owner::refusal::NoKey;
use crate::services::discord::{SharedData, shared_state::ChannelOwners};
use crate::services::tui_input::human_frame::history::v2::native::Ticket;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::writer::binding::{
    BindingEvent, BindingRecord, BindingTarget, ChannelBindingLog,
};
use crate::services::tui_prompt_dedupe::{self as dedupe, binding_context};
use crate::services::turn_orchestrator::PreKeyPin;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, SourceBinding, SourceGrant, SourceRelease,
};
use crate::services::{
    session_host,
    tui_input::human_frame::history::v2::{Expected, Source},
};
use serenity::model::id::ChannelId;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;

fn channel_owners(shared: &SharedData) -> Result<&ChannelOwners, &'static str> {
    shared
        .restart
        .native_channel_owners
        .get()
        .ok_or("native channel owner inactive")
}

fn verified_pin<'a>(
    ticket: &Ticket,
    events: &'a [BindingEvent],
) -> Result<(PreKeyPin, &'a BindingEvent), NoKey> {
    let target = ticket.key.target();
    let (event, new) = events
        .iter()
        .rev()
        .find_map(|event| match &event.record {
            BindingRecord::Bound { new, .. } if event.tmux_session == target["owner"] => {
                Some((event, new))
            }
            _ => None,
        })
        .ok_or("cold source binding not recorded")?;
    if event.channel_id != ticket.channel_id
        || event.provider != ShadowProvider::Claude
        || event.execution_nonce != target["execution_nonce"]
    {
        return Err("cold source execution changed".into());
    }
    let (session, path) = match new {
        BindingTarget::Pending {
            payload_session_id,
            payload_transcript_path,
        } => (payload_session_id.clone(), payload_transcript_path.clone()),
        BindingTarget::Source(source) => (source.session_id.clone(), source.path.clone()),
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
    let (offset, file) = if let Some(source) = &ticket.source {
        source.validate(&ticket.key)?;
        if source.session_id != session || source.transcript != path {
            return Err("native live source authority changed".into());
        }
        (source.offset, Some(source.file))
    } else {
        let expected = ticket.key.to_value()["attempt"]["source"].take();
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
        (offset, file)
    };
    if target["host"] == "tmux"
        && ticket.owning_episode.is_some()
        && (target["root"] != context.owner_runtime_root
            || context.owner_runtime_root != session_host::current_tmux_owner_marker()
            || context.host != binding_context::stable_host_identity()
            || event.tmux_session.is_empty()
            || binding_context::observe_spawn_nonce_marker(&event.tmux_session)
                != binding_context::SpawnNonceMarker::Known(event.execution_nonce.clone()))
    {
        return Err("native tmux target changed".into());
    }
    let pin = PreKeyPin {
        binding_seq: event.seq,
        session_id: session,
        transcript: path,
        offset,
        file,
        owner_root: context.owner_runtime_root,
    };
    if ticket.source.is_some() {
        verify_source(&bound_source(events, ticket, &pin)?)?;
    }
    Ok((pin, event))
}

fn bind_tmux_row(
    event: &BindingEvent,
    episode: &crate::services::tui_input::human_frame::history::v2::native::Episode,
    session: &str,
    path: &std::path::Path,
) -> Result<(), NoKey> {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::discord::inflight::{self, GuardedSaveOutcome, InflightTurnIdentity};

    let row =
        inflight::load_inflight_state_read_only_result(&ProviderKind::Claude, event.channel_id)?
            .ok_or("native tmux row missing")?;
    if row.provider != "claude"
        || row.channel_id != event.channel_id
        || row.effective_finalizer_turn_id() != episode.user_message_id
        || row.born_generation != episode.generation
        || row.turn_nonce.as_deref() != Some(episode.turn_nonce.as_str())
        || row.restart_mode.is_some()
        || row.rebind_origin
        || row.hosted_execution_nonce.is_some()
        || row.hosted_record_id.is_some()
        || row.host_locator.is_some()
    {
        return Err("native tmux row episode changed".into());
    }
    let path = path.to_str().ok_or("native tmux transcript is not UTF-8")?;
    if let Some(nonce) = &row.tmux_execution_nonce {
        return (nonce == &event.execution_nonce
            && row.tmux_session_name.as_deref() == Some(event.tmux_session.as_str())
            && row.session_id.as_deref() == Some(session)
            && row.output_path.as_deref() == Some(path)
            && row.runtime_kind == Some(RuntimeHandoffKind::ClaudeTui))
        .then_some(())
        .ok_or_else(|| "native tmux row execution changed".into());
    }
    let mut next = row.clone();
    next.tmux_execution_nonce = Some(event.execution_nonce.clone());
    next.tmux_session_name = Some(event.tmux_session.clone());
    next.session_id = Some(session.into());
    next.output_path = Some(path.into());
    next.input_fifo_path = None;
    next.runtime_kind = Some(RuntimeHandoffKind::ClaudeTui);
    let outcome = inflight::stamp_runtime_handoff_if_matches_identity(
        (&row, &mut next),
        &InflightTurnIdentity::from_state(&row),
        "native_binding::bind_tmux_row",
    );
    (outcome == GuardedSaveOutcome::Saved)
        .then_some(())
        .ok_or_else(|| format!("native tmux row CAS refused: {outcome:?}").into())
}

pub(in crate::services::discord::turn_finalizer) fn legacy_ordinal(ticket: &Ticket) -> Option<u64> {
    let bindings = ChannelBindingLog::new(ticket.channel_id, ShadowProvider::Claude);
    let events = bindings.binding_history(ticket.channel_id).ok()?;
    let (pin, _) = verified_pin(ticket, &events).ok()?;
    Some(pin.binding_seq)
}

pub(in crate::services::discord) async fn pin_channel_source(
    shared: &Arc<SharedData>,
    namespace: &str,
    ticket: &Ticket,
    owner: &ChannelOwner,
) -> Result<(), NoKey> {
    if namespace != format!("{}/{}", shared.provider.as_str(), shared.token_hash)
        || ticket.key.provider() != Some(shared.provider.as_str())
    {
        return Err("native source domain changed".into());
    }
    let id = channel_attempt(namespace, ticket)?;
    let original = owner.lock().await.native_ticket(&id);
    if original.is_none_or(|known| known.key != ticket.key) {
        return Err("native live original changed".into());
    }
    if shared.provider == ProviderKind::Codex {
        let bindings = ChannelBindingLog::new(ticket.channel_id, ShadowProvider::Codex);
        return bind_codex(shared, &bindings, &id, ticket, true)
            .await
            .map_err(NoKey::from);
    }
    let bindings = ChannelBindingLog::new(ticket.channel_id, ShadowProvider::Claude);
    let pin = {
        let events = bindings.binding_history(ticket.channel_id)?;
        let (pin, event) = verified_pin(ticket, &events)?;
        if ticket.key.host() == Some("tmux")
            && !crate::services::tui_o::cutover::owns_output(ticket.channel_id)
            && let Some(episode) = &ticket.owning_episode
        {
            bind_tmux_row(event, episode, &pin.session_id, &pin.transcript)?;
        }
        pin
    };
    let Some(source) = ticket.source.as_ref() else {
        let mailbox = shared.mailbox(ChannelId::new(ticket.channel_id));
        let wanted = ticket.clone();
        mailbox
            .v2_request(move |slot| {
                slot.as_mut()
                    .ok_or("cold source owner missing")?
                    .pin_source(wanted, pin)
            })
            .await?;
        return bind_channel_pending(shared, &bindings, &id, ticket, true)
            .await
            .map_err(NoKey::from);
    };
    channel_owners(shared)?
        .bind_source(ticket.channel_id, &id, source.clone(), pin.binding_seq)
        .await
        .map_err(NoKey::from)
}

pub(in crate::services::discord::turn_finalizer) fn channel_attempt(
    namespace: &str,
    ticket: &Ticket,
) -> Result<AttemptId, String> {
    let key = ticket
        .key
        .nonce()
        .filter(|nonce| !nonce.is_empty())
        .ok_or("native source attempt missing")?;
    Ok(AttemptId {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
    })
}

async fn bind_codex(
    shared: &Arc<SharedData>,
    bindings: &dyn BindingEvents,
    id: &AttemptId,
    ticket: &Ticket,
    before_key: bool,
) -> Result<(), String> {
    let channel = ticket.channel_id;
    let target = ticket.key.target();
    let logical = target["owner"]
        .as_str()
        .ok_or("Codex source owner missing")?;
    let nonce = target["execution_nonce"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("Codex execution missing")?;
    let context = binding_context::execution_context("codex", nonce)?;
    if context.channel_id != Some(channel) || context.tmux_session != logical {
        return Err("Codex launch owner changed".into());
    }
    if before_key && ticket.source.is_none() {
        if !matches!(ticket.key.expected(), Some(Expected::PreSource { .. })) {
            return Err("Codex source expectation missing".into());
        }
        return Ok(());
    }
    let events = bindings.binding_history(channel)?;
    let event = events
        .iter()
        .rev()
        .find(|event| {
            event.tmux_session == logical && matches!(event.record, BindingRecord::Bound { .. })
        })
        .ok_or("Codex binding absent")?;
    if event.provider != ShadowProvider::Codex
        || event.channel_id != channel
        || event.execution_nonce != nonce
    {
        return Err("Codex binding changed".into());
    }
    let (bound, _) = event
        .resolved_source(&events)?
        .ok_or("Codex rollout unresolved")?;
    let source = if let Some(source) = &ticket.source {
        source.clone()
    } else {
        let (startup, offset) =
            crate::services::codex::herdr_turn::verified_start(channel, logical, nonce)?;
        if startup != *bound {
            return Err("Codex startup binding changed".into());
        }
        Source {
            target: target.clone(),
            provider: "codex".into(),
            session_id: startup.session_id,
            transcript: startup.path,
            file: [startup.dev, startup.ino],
            offset,
            binding_watermark: None,
        }
    };
    if source.session_id != bound.session_id
        || source.transcript != bound.path
        || source.file != [bound.dev, bound.ino]
    {
        return Err("Codex rollout identity changed".into());
    }
    source.validate(&ticket.key)?;
    channel_owners(shared)?
        .bind_source(channel, id, source, event.seq)
        .await
}

pub(in crate::services::discord::turn_finalizer) async fn bind_channel_pending(
    shared: &Arc<SharedData>,
    bindings: &dyn BindingEvents,
    id: &AttemptId,
    ticket: &Ticket,
    before_key: bool,
) -> Result<(), String> {
    if shared.provider == ProviderKind::Codex {
        return bind_codex(shared, bindings, id, ticket, before_key).await;
    }
    let channel = ticket.channel_id;
    let id_channel = ChannelId::new(channel);
    let mailbox = shared.mailbox(id_channel);
    let persistence = shared.queue_persistence_context(&ProviderKind::Claude, id_channel);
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
    let owners = channel_owners(shared)?;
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
        if before_key && intent.pin.offset == 0 {
            return Ok(());
        }
        resolve_pending(channel, bindings, &intent.ticket, &intent.pin)?;
        let events = bindings.binding_events_since(channel, 0)?;
        let verified = bound_source(&events, &intent.ticket, &intent.pin)?;
        verify_source(&verified)?;
        let source = Source {
            target: intent.ticket.key.target(),
            provider: "claude".into(),
            session_id: verified.session_id,
            transcript: verified.path,
            file: [verified.dev, verified.ino],
            offset: intent.pin.offset,
            binding_watermark: match intent.ticket.key.expected() {
                Some(Expected::PreSource {
                    binding_watermark, ..
                }) => binding_watermark.map(str::to_owned),
                _ => None,
            },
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
    let target = ticket.key.target();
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
    let target = ticket.key.target();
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

impl ChannelOwners {
    pub(in crate::services::discord) async fn bind_source(
        &self,
        channel: u64,
        attempt: &AttemptId,
        source: crate::domain::human_input::native_source::Source,
        ordinal: u64,
    ) -> Result<(), String> {
        use crate::services::tui_o::shadow::capture::SourceCapture;
        let root = self.activation_root();
        if attempt.namespace != root.namespace() {
            return Err("native source namespace changed".into());
        }
        let (key, binding) =
            SourceBinding::for_source(&attempt.namespace, channel, &source, ordinal)?;
        let owner = self.channel(channel).await?;
        if owner
            .lock()
            .await
            .source_route(&key)
            .is_some_and(|route| route.release.is_none())
        {
            return owner
                .lock()
                .await
                .bind_exact_source(
                    attempt,
                    source,
                    ordinal,
                    binding.start,
                    Some((binding, None)),
                )
                .await
                .map_err(|error| format!("{error:?}"));
        }
        let attempt = attempt.clone();
        let device = binding.file[0];
        let lock_key = root.source_lock_key(&key);
        let runtime = tokio::runtime::Handle::current();
        let prior = {
            let root = root.clone();
            let key = key.clone();
            let lock_key = lock_key.clone();
            let session = binding.session.clone();
            tokio::task::spawn_blocking(move || {
                session_host::with_session_temp_source_authority(&lock_key, || {
                    root.source_route(&key, device, &session)
                })
                .map_err(|error| format!("{error:?}"))
            })
            .await
            .map_err(|error| error.to_string())??
        };
        let predecessor = match &prior {
            Some((_, route)) if route.binding.namespace != attempt.namespace => {
                return Err("native source is owned by another token namespace".into());
            }
            Some((_, route)) if route.binding.channel != channel => {
                Some(self.channel(route.binding.channel).await?)
            }
            _ => None,
        };
        tokio::task::spawn_blocking(move || {
            session_host::with_session_temp_source_authority(&lock_key, move || {
                let newest = root
                    .source_route(&key, binding.file[0], &binding.session)
                    .map_err(|error| format!("{error:?}"))?;
                if prior != newest {
                    return Err("native source ownership changed".into());
                }
                runtime.block_on(async move {
                    let first = newest.is_none();
                    if let Some((old_key, old)) = newest {
                        if old.binding.channel == channel {
                            if old_key != key || old.release.is_some() {
                                return Err(
                                    "native source cannot reenter its closed ownership".into()
                                );
                            }
                        } else {
                            let predecessor =
                                predecessor.ok_or("native predecessor unavailable")?;
                            let sealed =
                                old.seal.ok_or("native source predecessor is still open")?;
                            let release = SourceRelease {
                                serial: old.serial,
                                from: old.binding.clone(),
                                to: binding.clone(),
                                to_attempt: attempt.clone(),
                                through: sealed.through,
                                digest: sealed.digest,
                            };
                            if old.release.as_ref().is_some_and(|saved| saved != &release)
                                || source.offset < release.through
                            {
                                return Err("native source handoff coordinate changed".into());
                            }
                            let witness = crate::services::tui_o::shadow::SourceId {
                                session_id: source.session_id.clone(),
                                path: source.transcript.clone(),
                                dev: source.file[0],
                                ino: source.file[1],
                            };
                            SourceCapture::reopen(witness, release.through, &release.digest)
                                .map_err(|error| error.to_string())?;
                            predecessor
                                .lock()
                                .await
                                .check_source_release(&old_key, &release)
                                .map_err(|error| format!("{error:?}"))?;
                            root.pin_source_address(
                                &key,
                                binding.file[0],
                                &old.binding,
                                old.serial,
                            )
                            .map_err(|error| format!("{error:?}"))?;
                            owner
                                .lock()
                                .await
                                .stage_source_grant(
                                    &attempt,
                                    SourceGrant {
                                        source: source.clone(),
                                        release: release.clone(),
                                    },
                                )
                                .await
                                .map_err(|error| format!("{error:?}"))?;
                            predecessor
                                .lock()
                                .await
                                .release_source(old_key, release.clone())
                                .await
                                .map_err(|error| format!("{error:?}"))?;
                            return owner
                                .lock()
                                .await
                                .bind_exact_source(
                                    &attempt,
                                    source,
                                    ordinal,
                                    binding.start,
                                    Some((binding, Some(release))),
                                )
                                .await
                                .map_err(|error| format!("{error:?}"));
                        }
                    }
                    if first {
                        root.pin_source_address(&key, binding.file[0], &binding, 1)
                            .map_err(|error| format!("{error:?}"))?;
                    }
                    owner
                        .lock()
                        .await
                        .bind_exact_source(
                            &attempt,
                            source,
                            ordinal,
                            binding.start,
                            Some((binding, None)),
                        )
                        .await
                        .map_err(|error| format!("{error:?}"))
                })
            })
        })
        .await
        .map_err(|error| error.to_string())?
    }

    pub async fn recover_source_grants(
        &self,
        channel: u64,
        owner: &ChannelOwner,
    ) -> Result<(), String> {
        let staged = owner.lock().await.staged_source_grants();
        for (attempt, grant) in staged {
            self.bind_source(channel, &attempt, grant.source, grant.release.to.ordinal)
                .await?;
        }
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn bind_source_for_tests(
        &self,
        channel: u64,
        attempt: &AttemptId,
        source: crate::domain::human_input::native_source::Source,
        ordinal: u64,
    ) -> Result<(), String> {
        self.bind_source(channel, attempt, source, ordinal).await
    }
}
