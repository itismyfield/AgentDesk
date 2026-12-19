//! A Claude thread reserves the source frontier its writer will own.

use crate::services::tui_o::writer::binding::{
    BindingEvent, BindingEvents, BindingRecord, ChannelBindingLog,
};
use crate::services::tui_o::{
    channel_policy::BootChannels,
    shadow::{ShadowProvider, SourceId, capture::same_file},
};
use crate::services::tui_prompt_dedupe::binding_context::{
    BindingContext, SpawnNonceMarker, execution_context, observe_spawn_nonce_marker,
};
use crate::services::tui_prompt_dedupe::binding_events::{self as p5, claude_fold};
use crate::services::{agent_protocol::RuntimeHandoffKind, session_host};

#[cfg(unix)]
pub fn launch_policy(channel: u64) -> Option<String> {
    use crate::services::tui_o::channel_policy::Adoption;
    super::test_override::with_channels(|snapshot| {
        let child = snapshot?.child(channel)?.ok()?;
        (child.kind == RuntimeHandoffKind::ClaudeTui
            && child.candidate.late_adopt_origin()
            && child.candidate.peek() == Adoption::Deferred)
            .then(|| BindingContext::claude_thread_writer_policy(child.parent))
    })
}

/// Whether a cold tmux resume of `native` in this thread is one the reservation refuses for want
/// of a hook-verified binding. A history that cannot be read answers false, so the refusal stands.
#[cfg(unix)]
pub fn cold_resume_unverified(channel: u64, native: &str) -> bool {
    launch_policy(channel).is_some()
        && matches!(claude_fold::names_session(channel, native), Ok(false))
}

#[cfg(unix)]
pub fn reserve_resume(
    channel: u64,
    session: &str,
    native: &str,
    path: &std::path::Path,
    pane: crate::services::claude::tui_session_launch::ResumePane<'_>,
) -> Result<(), String> {
    use crate::services::claude::tui_session_launch::ResumePane;
    use crate::services::session_host::with_tmux_source_authority;
    let selected = !matches!(
        pane,
        ResumePane::BeforeKey {
            selected: false,
            ..
        }
    );
    let child = super::test_override::with_channels(|snapshot| snapshot?.child(channel)?.ok())
        .filter(|child| child.kind == RuntimeHandoffKind::ClaudeTui);
    let Some(child) = child else {
        return if selected {
            Err("the Claude thread policy changed before reservation".into())
        } else {
            Ok(())
        };
    };
    let _body_fence = child.candidate.lock_thread_body();
    let adoption = child.candidate.lock();
    if adoption.owned() {
        if let ResumePane::BeforeKey {
            nonce, warm: false, ..
        } = pane
        {
            let expected = nonce
                .and_then(|nonce| own_context(channel, session, nonce))
                .filter(|context| context.launch_mode == "resume")
                .and_then(|context| context.expected_native_session_id);
            return claude_fold::check_thread_resume(
                channel,
                child.parent,
                session,
                native,
                expected.as_deref(),
                path,
            )
            .map_err(|error| error.to_string());
        }
        return Ok(());
    }
    if !selected {
        return Ok(());
    }
    with_tmux_source_authority(session, |authority| {
        if let ResumePane::BeforeKey { nonce, warm, .. } = pane {
            let current = observe_spawn_nonce_marker(session);
            match (nonce, current) {
                (None, SpawnNonceMarker::Absent) if warm => {}
                (Some(expected), SpawnNonceMarker::Known(actual)) if expected == actual => {
                    let context = own_context(channel, session, &actual)
                        .ok_or("the Claude pane changed before writer reservation")?;
                    if !warm && context.launch_mode == "resume" {
                        if context.expected_native_session_id.as_deref() != Some(native) {
                            return Err(
                                "the Claude resume native session changed before its first key"
                                    .into(),
                            );
                        }
                    } else if context.claude_thread_writer_parent() == Some(child.parent)
                        && context.expected_native_session_id.as_deref() == Some(native)
                    {
                        return Ok(());
                    }
                }
                _ => return Err("the Claude pane changed before writer reservation".into()),
            }
        }
        let transcript = (path, matches!(pane, ResumePane::Cold));
        claude_fold::reserve_thread_resume(
            channel,
            child.parent,
            authority,
            native,
            transcript,
            || {
                if matches!(pane, ResumePane::BeforeKey { warm: false, .. }) {
                    return Err(std::io::Error::other(
                        "the Claude resume source changed before its first key",
                    ));
                }
                let (started, finished) = child.candidate.sends();
                if started != finished
                    || crate::services::tui_prompt_dedupe::terminal_custody::retains_channel(
                        channel,
                    )
                    .map_err(std::io::Error::other)?
                {
                    return Err(std::io::Error::other(
                        "the earlier turn still owns delivery",
                    ));
                }
                Ok(())
            },
        )
        .map_err(|error| error.to_string())
    })
}

fn tmux_context(channel: u64, session: &str) -> Option<BindingContext> {
    use crate::domain::host_observation::HostKind;
    use crate::services::session_host::{HostKindMarker, read_host_kind_marker};
    let SpawnNonceMarker::Known(nonce) = observe_spawn_nonce_marker(session) else {
        return None;
    };
    let context = own_context(channel, session, &nonce)?;
    (context.claude_thread_writer_parent().is_some()
        || read_host_kind_marker(session) == HostKindMarker::Known(HostKind::Tmux))
    .then_some(context)
}

pub(crate) fn reserve_herdr_child(
    channel: u64,
    parent: u64,
    session: &str,
    reserve: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    use crate::services::tui_o::channel_policy::Adoption;
    let child = super::test_override::with_channels(|boot| boot?.child(channel)?.ok())
        .filter(|child| child.parent == parent && child.kind == RuntimeHandoffKind::ClaudeTui)
        .ok_or("child delivery policy changed")?;
    let _body_fence = child.candidate.lock_thread_body();
    let adoption = child.candidate.lock();
    if !matches!(*adoption, Adoption::Committed)
        && !(*adoption == Adoption::Deferred && child.candidate.late_adopt_origin())
    {
        return Err("child writer unavailable".into());
    }
    session_host::with_tmux_source_authority(session, |_| {
        let (started, finished) = child.candidate.sends();
        if started != finished
            || crate::services::tui_prompt_dedupe::terminal_custody::retains_channel(channel)?
        {
            return Err("previous child delivery still held".into());
        }
        reserve()
    })
}

pub async fn accept_held_body(channel: u64) -> bool {
    use crate::services::tui_o::channel_policy::Adoption;
    let Some(child) = super::test_override::with_channels(|boot| boot?.child(channel)?.ok()) else {
        return false;
    };
    if child.kind != RuntimeHandoffKind::ClaudeTui || !child.candidate.late_adopt_origin() {
        return false;
    }
    let mut decision = child.candidate.first_changes();
    while child.candidate.peek() == Adoption::Deferred {
        if decision.changed().await.is_err() {
            return false;
        }
    }
    child.candidate.peek() == Adoption::Committed
}

pub fn restored_kind(
    channel: u64,
    tmux: Option<&str>,
    native_session: Option<&str>,
) -> Option<RuntimeHandoffKind> {
    let native_session = native_session?;
    if !super::thread_child(channel) {
        return None;
    }
    let tmux = tmux?;
    let context = tmux_context(channel, tmux)?;
    if context.expected_native_session_id.as_deref() != Some(native_session) {
        return None;
    }
    crate::services::tmux_common::resolve_tmux_runtime_kind_marker(tmux).or_else(|| {
        context
            .claude_thread_writer_parent()
            .map(|_| RuntimeHandoffKind::ClaudeTui)
    })
}

fn own_context(channel: u64, session: &str, nonce: &str) -> Option<BindingContext> {
    let context = execution_context("claude", nonce).ok()?;
    (context.channel_id == Some(channel)
        && context.tmux_session == session
        && context.owner_runtime_root == session_host::current_tmux_owner_marker())
    .then_some(context)
}

pub(in crate::services::tui_o) fn owns_binding_context(event: &BindingEvent) -> bool {
    event.provider == ShadowProvider::Claude
        && own_context(
            event.channel_id,
            &event.tmux_session,
            &event.execution_nonce,
        )
        .is_some()
}

fn matches_marker(event: &BindingEvent) -> bool {
    match observe_spawn_nonce_marker(&event.tmux_session) {
        SpawnNonceMarker::Known(current) => current == event.execution_nonce,
        SpawnNonceMarker::Absent => true,
        SpawnNonceMarker::Unreadable => false,
    }
}

pub(in crate::services::tui_o) fn matches_startup(event: &BindingEvent) -> bool {
    use crate::services::tui_prompt_dedupe::binding_context::{ContextPresence, context_presence};
    matches_marker(event)
        && match context_presence("claude", &event.execution_nonce) {
            ContextPresence::Absent => true,
            ContextPresence::Present => owns_binding_context(event),
            ContextPresence::Unknown => false,
        }
}

pub(in crate::services::tui_o) fn matches_prelaunch_source(
    event: &BindingEvent,
    native: &str,
) -> bool {
    !native.is_empty() && owns_binding_context(event) && matches_marker(event)
}

pub(in crate::services::tui_o) fn hook_verified(event: &BindingEvent, source: &SourceId) -> bool {
    event.provider == ShadowProvider::Claude && !event.tmux_session.is_empty() && !event.execution_nonce.is_empty()
        && p5::claude_fold::verified_claude_sources(event.channel_id).is_ok_and(|events| {
            events.iter().any(|proof| {
                proof.seq == event.seq && proof.tmux_session == event.tmux_session
                    && proof.execution_nonce.as_deref() == Some(event.execution_nonce.as_str())
                    && matches!(&proof.new,
                        p5::BindingTarget::Source(bound) | p5::BindingTarget::Resolved { source: bound, .. }
                        if bound == source)
            })
        })
}

pub(in crate::services::tui_o) fn empty_pending(path: &std::path::Path) -> bool {
    !path.as_os_str().is_empty()
        && match std::fs::symlink_metadata(path) {
            Ok(meta) => meta.is_file() && meta.len() == 0,
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        }
}

fn empty_expected_transcript(context: &BindingContext) -> bool {
    use std::{fs, io::ErrorKind};
    let (Some(root), Some(native)) = (&context.provider_root, &context.expected_native_session_id)
    else {
        return false;
    };
    if !root.is_absolute() || uuid::Uuid::parse_str(native).is_err() {
        return false;
    }
    match fs::symlink_metadata(root) {
        Err(error) if error.kind() == ErrorKind::NotFound => return true,
        Ok(meta) if meta.is_dir() => {}
        _ => return false,
    }
    let Ok(mut projects) = fs::read_dir(root) else {
        return false;
    };
    let name = format!("{native}.jsonl");
    projects.all(|entry| {
        entry.is_ok_and(|entry| {
            entry.file_type().is_ok_and(|kind| {
                !kind.is_symlink() && (!kind.is_dir() || empty_pending(&entry.path().join(&name)))
            })
        })
    })
}

pub(in crate::services::tui_o) fn superseded_before_binding(
    binding: &BindingEvent,
    source: &SourceId,
    ended: &str,
    installing: Option<&str>,
) -> bool {
    let channel = binding.channel_id;
    let pane = &binding.tmux_session;
    if ended == binding.execution_nonce || !owns_binding_context(binding) {
        return false;
    }
    let Some(context) = own_context(channel, pane, ended) else {
        return false;
    };
    let marker = observe_spawn_nonce_marker(pane);
    let marker_owned = match (installing, marker) {
        (None, SpawnNonceMarker::Absent) => true,
        (None, SpawnNonceMarker::Known(marker)) => marker == ended,
        (Some(new), SpawnNonceMarker::Known(marker)) => {
            marker == new
                && new != ended
                && new != binding.execution_nonce
                && own_context(channel, pane, new).is_some()
        }
        _ => false,
    };
    marker_owned
        && p5::claude_history(channel, pane, Some(&binding.execution_nonce)).is_ok_and(
            |(pin, history)| {
                pin.as_ref().is_some_and(|pin| {
                    same_file(source, pin)
                        && hook_verified(binding, pin)
                        && history.complete
                        && history.awaiting.is_none()
                        && history
                            .current
                            .is_some_and(|current| current.pin.as_ref() == Some(pin))
                })
            },
        )
        && empty_expected_transcript(&context)
}

pub(crate) fn protected_launch(event: &BindingEvent) -> Option<BindingContext> {
    let context = own_context(
        event.channel_id,
        &event.tmux_session,
        &event.execution_nonce,
    )?;
    context.claude_thread_writer_parent().map(|_| context)
}

pub(super) fn holds_tmux_body(channel: u64, session: &str) -> bool {
    super::test_override::with_channels(|snapshot| {
        snapshot.is_some_and(|snapshot| holds_body(snapshot, channel, Some(session)))
    })
}

fn protected_for(snapshot: &BootChannels, context: Option<BindingContext>) -> bool {
    let Some(context) = context else { return false };
    context.claude_thread_writer_parent().is_some_and(|parent| {
        snapshot.channels().contains(&parent)
            && snapshot.kind(parent) == Some(RuntimeHandoffKind::ClaudeTui)
            && context.channel_id.is_some_and(|channel| {
                snapshot
                    .child(channel)
                    .is_none_or(|child| child.is_ok_and(|child| child.parent == parent))
            })
    })
}

pub(super) fn held_runtime_context(channel: u64, session: &str) -> bool {
    tmux_context(channel, session).is_some_and(|ctx| ctx.claude_thread_writer_parent().is_some())
}

fn resume_under(snapshot: &BootChannels, channel: u64, session: Option<&str>) -> bool {
    match claude_fold::read_thread_resumes(channel) {
        Ok(resumes) => resumes.iter().any(|entry| {
            session.is_none_or(|session| session == entry.tmux)
                && snapshot.channels().contains(&entry.parent)
                && snapshot.kind(entry.parent) == Some(RuntimeHandoffKind::ClaudeTui)
                && snapshot
                    .child(channel)
                    .is_none_or(|child| child.is_ok_and(|child| child.parent == entry.parent))
        }),
        Err(_) => {
            snapshot.child(channel).is_some_and(|child| {
                child.is_ok_and(|child| child.kind == RuntimeHandoffKind::ClaudeTui)
            }) || snapshot.unresolved_child(channel).is_some()
        }
    }
}

/// For claims without a tmux name, use the checked child's recorded source scopes.
pub(super) fn holds_body(snapshot: &BootChannels, channel: u64, session: Option<&str>) -> bool {
    if resume_under(snapshot, channel, session) {
        return true;
    }
    let known = |session: &str| protected_for(snapshot, tmux_context(channel, session));
    if session.is_some_and(known) {
        return true;
    }
    ChannelBindingLog::new(channel, ShadowProvider::Claude)
        .binding_events_since(channel, 0)
        .is_ok_and(|events| {
            events.iter().rev().any(|event| {
                !matches!(event.record, BindingRecord::Rejected { .. })
                    && session.is_none_or(|session| session == event.tmux_session)
                    && (known(&event.tmux_session)
                        || protected_for(snapshot, protected_launch(event)))
            })
        })
}

/// The transport rechecks the durable reservation under the same fence as publication.
pub(super) fn resume_fenced(channel: u64, session: Option<&str>, parent: Option<u64>) -> bool {
    !claude_fold::read_thread_resumes(channel).is_ok_and(|resumes| {
        !resumes.iter().any(|entry| {
            parent.is_none_or(|parent| entry.parent == parent)
                && session.is_none_or(|session| session == entry.tmux)
        })
    })
}

pub fn record_restored(destination: &poise::serenity_prelude::GuildChannel, session: &str) {
    use crate::services::session_host::surface_policy::VerifiedSurface;
    let parent = VerifiedSurface::checked_parent(destination);
    let resumed = claude_fold::read_thread_resumes(destination.id.get()).is_ok_and(|entries| {
        entries
            .iter()
            .any(|entry| Some(entry.parent) == parent && entry.tmux == session)
    });
    if parent.is_some()
        && (resumed
            || tmux_context(destination.id.get(), session)
                .as_ref()
                .and_then(BindingContext::claude_thread_writer_parent)
                == parent)
    {
        super::record_thread_child(destination, false);
    }
}
