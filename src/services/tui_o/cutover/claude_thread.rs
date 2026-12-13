//! A Claude thread reserves the source frontier its writer will own.

use crate::services::tui_o::writer::binding::{
    BindingEvent, BindingEvents, BindingRecord, ChannelBindingLog,
};
use crate::services::tui_o::{channel_policy::BootChannels, shadow::ShadowProvider};
use crate::services::tui_prompt_dedupe::binding_context::{
    BindingContext, SpawnNonceMarker, execution_context, observe_spawn_nonce_marker,
};
use crate::services::tui_prompt_dedupe::binding_events::claude_fold;
use crate::services::{agent_protocol::RuntimeHandoffKind, session_host};

#[cfg(unix)]
pub fn reserve_resume(
    channel: u64,
    session: &str,
    native: &str,
    path: &std::path::Path,
    nonce: Option<&str>,
) -> Result<(), String> {
    let Some(child) =
        super::test_override::with_channels(|snapshot| snapshot?.child(channel)?.ok())
            .filter(|child| child.kind == RuntimeHandoffKind::ClaudeTui)
    else {
        return Ok(());
    };
    let _body_fence = child.candidate.lock_thread_body();
    let adoption = child.candidate.lock();
    if !adoption.owned() {
        return Err("the Claude thread writer is not initialized".into());
    }
    let expected = nonce
        .and_then(|nonce| own_context(channel, session, nonce))
        .filter(|context| context.launch_mode == "resume")
        .and_then(|context| context.expected_native_session_id);
    claude_fold::check_thread_resume(
        channel,
        child.parent,
        session,
        native,
        expected.as_deref(),
        path,
    )
    .map_err(|error| error.to_string())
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
