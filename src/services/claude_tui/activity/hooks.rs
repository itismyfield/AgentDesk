//! HTTP ingress supplies original envelope evidence after source admission and local Stop handling.
use super::{Ledger, SOURCE_LIMIT, Source, Turn, entry, fold, installable, ledger, read_source};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::claude_tui::hook_server::HookEventKind;
use crate::services::tui_prompt_dedupe as dedupe;
use crate::services::tui_prompt_dedupe::binding_context::{
    self as context, BindingContext, CapturedContext,
};
use crate::services::tui_prompt_dedupe::binding_events;
use axum::http::HeaderMap;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub(super) struct Prompt {
    nonce: String,
    channel: u64,
    native: String,
    path: PathBuf,
    file: Option<(u64, u64)>,
    id: String,
    pub(super) at: DateTime<Utc>,
    pub(super) stopped: bool,
}

impl Prompt {
    fn names(&self, source: &Source) -> bool {
        self.nonce == source.nonce
            && self.channel == source.channel
            && self.native == source.native
            && self.path == source.path
            && self
                .file
                .is_none_or(|file| file == source.file && self.at >= source.visit)
    }

    pub(super) fn matches(&self, source: &Source, turn: &Turn) -> bool {
        self.names(source)
            && turn.at >= source.visit
            && turn.prompt.as_deref() == Some(self.id.as_str())
    }
}

fn before_pin(ctx: &BindingContext, native: &str, path: &Path) -> bool {
    ctx.owner_runtime_root == crate::services::session_host::current_tmux_owner_marker()
        && matches!(context::observe_spawn_nonce_marker(&ctx.tmux_session),
            context::SpawnNonceMarker::Known(nonce) if nonce == ctx.execution_nonce)
        && ctx.provider_root.as_deref().is_some_and(|root| {
            crate::services::claude_tui::source_verify::is_top_level_transcript(root, path, native)
        })
        && dedupe::runtime_binding_for_tmux_session(&ctx.tmux_session).is_some_and(|binding| {
            binding.runtime_kind == RuntimeHandoffKind::ClaudeTui
                && ((binding.session_id.as_deref() == Some(native)
                    && Path::new(binding.relay_output_path()) == path)
                    || ctx.channel_id.is_some_and(|channel| {
                        binding_events::claude_history(
                            channel,
                            &ctx.tmux_session,
                            Some(&ctx.execution_nonce),
                        )
                        .is_ok_and(|(_, history)| {
                            history.complete
                                && history
                                    .awaiting
                                    .is_some_and(|visit| visit.session == native)
                        })
                    }))
        })
}

fn remember_prompt(session: &str, source: Option<&Source>, mut prompt: Prompt) {
    let mut state = ledger();
    let pending = &mut state.pending_prompts;
    if let Some(old) = pending.get(session) {
        if old.nonce == prompt.nonce {
            let same_prompt = old.channel == prompt.channel
                && old.native == prompt.native
                && old.path == prompt.path
                && old.id == prompt.id;
            if old.at > prompt.at
                || (old.at == prompt.at && !prompt.stopped)
                || (same_prompt && old.stopped)
                || (!same_prompt && prompt.stopped)
            {
                return;
            }
            if same_prompt && prompt.stopped {
                prompt.file = prompt.file.or(old.file);
            }
        }
    } else if pending.len() >= SOURCE_LIMIT
        && let Some(old) = pending
            .iter()
            .min_by_key(|(_, old)| old.at)
            .map(|(key, _)| key.clone())
    {
        pending.remove(&old);
    }
    pending.insert(session.to_owned(), prompt);
    if let Some(entry) = source.and_then(|source| state.entries.get_mut(source)) {
        entry.revision += 1;
    }
    super::poll::CHANGED.notify_one();
}

pub fn note_hook(
    accepted: bool,
    headers: &HeaderMap,
    provider: &str,
    kind: &HookEventKind,
    payload: &Value,
    continuing: bool,
) {
    if !accepted || provider != "claude" {
        return;
    }
    let Some(envelope) = headers
        .get(context::BINDING_HEADER)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| context::decode_binding_header(h).ok())
    else {
        return;
    };
    let CapturedContext::Captured(ctx) = envelope.context else {
        return;
    };
    let Some(at) = headers
        .get("x-agentdesk-relay-published-at")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.parse::<DateTime<Utc>>().ok())
    else {
        return;
    };
    if at > Utc::now()
        || at < ctx.created_at
        || !context::execution_context("claude", &ctx.execution_nonce)
            .is_ok_and(|canonical| canonical == *ctx)
    {
        return;
    }
    let (Some(native), Some(path), Some(channel)) = (
        payload["session_id"].as_str(),
        payload["transcript_path"].as_str().map(Path::new),
        ctx.channel_id,
    ) else {
        return;
    };
    let source = Source::current(&ctx.tmux_session);
    if source.as_ref().is_some_and(|source| {
        source.nonce != ctx.execution_nonce
            || at < source.visit
            || native != source.native
            || path != source.path.as_path()
    }) || ((payload["agent_id"].is_string() || payload["agent_transcript_path"].is_string())
        && *kind != HookEventKind::SubagentStop)
    {
        return;
    }
    super::poll::start();
    let final_stop = *kind == HookEventKind::Stop && !continuing;
    let prompt_id = payload["prompt_id"].as_str();
    if *kind == HookEventKind::UserPromptSubmit || (final_stop && source.is_none()) {
        if at < *super::super::readiness::STARTED {
            return;
        }
        let Some(id) = prompt_id.filter(|id| !id.is_empty()) else {
            return;
        };
        if source.is_none() && !before_pin(&ctx, native, path) {
            return;
        }
        remember_prompt(
            &ctx.tmux_session,
            source.as_ref(),
            Prompt {
                nonce: ctx.execution_nonce.clone(),
                channel,
                native: native.into(),
                path: path.to_owned(),
                file: source.as_ref().map(|source| source.file),
                id: id.into(),
                at,
                stopped: final_stop,
            },
        );
    }
    let Some(source) = source else { return };
    let Some(mut frame) = read_source(&source) else {
        return;
    };
    let stale = frame.turn.as_ref().is_some_and(|turn| at < turn.at);
    let other_prompt = frame
        .turn
        .as_ref()
        .is_some_and(|turn| prompt_id.is_some_and(|id| Some(id) != turn.prompt.as_deref()));
    if !final_stop
        && !matches!(
            kind,
            HookEventKind::UserPromptSubmit
                | HookEventKind::PreToolUse
                | HookEventKind::PostToolUse
                | HookEventKind::SubagentStop
        )
        && frame.caught_up()
        && (stale || other_prompt)
    {
        return;
    }
    if *kind == HookEventKind::SubagentStop {
        frame.children.stop(&source, payload, at);
    }
    let mut state = ledger();
    if Source::current(&source.session).as_ref() != Some(&source) {
        return;
    }
    let Ledger {
        entries,
        pending_prompts,
    } = &mut *state;
    let stopped = prompt_id.or_else(|| frame.turn.as_ref()?.prompt.as_deref());
    let stops_pending = final_stop
        && pending_prompts.get(&source.session).is_some_and(|pending| {
            pending.names(&source) && stopped == Some(pending.id.as_str()) && pending.at <= at
        });
    if final_stop && (stale || (other_prompt && !stops_pending)) {
        return;
    }
    let Some(entry) = entry(entries, &source) else {
        return;
    };
    if !installable(entry, &source, &frame) {
        return;
    }
    let before = entry.clone();
    fold(entry, pending_prompts, &source, &frame);
    if !entry.tainted {
        if *kind == HookEventKind::Stop {
            if continuing || (!other_prompt && frame.caught_up() && frame.terminal == 0) {
                entry.continuation = frame.stamp.len;
            }
            if final_stop {
                if !other_prompt {
                    entry.prompted = None;
                }
                entry.stop_prompt(stopped, at);
                if stops_pending {
                    pending_prompts.remove(&source.session);
                }
            }
        }
        if matches!(kind, HookEventKind::PreToolUse | HookEventKind::PostToolUse)
            && (!frame.caught_up() || frame.terminal == 0)
            && let Some(id) = payload["tool_use_id"].as_str()
        {
            entry.tools.record(
                &frame,
                id,
                at,
                *kind == HookEventKind::PostToolUse,
                payload["prompt_id"].as_str(),
            );
        }
    }
    entry.tools.reconcile(&frame);
    if *entry != before {
        entry.revision += 1;
        super::poll::CHANGED.notify_one();
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn deliver_hook_for_tests(session: &str, kind: HookEventKind, tool_use_id: Option<&str>) {
    let source = Source::checked(session, || {
        dedupe::runtime_binding_for_tmux_session(session)
    })
    .unwrap_or_else(|why| panic!("{session} has no bound activity source for its hooks: {why}"));
    let prompt = read_source(&source).and_then(|frame| frame.turn?.prompt);
    let payload = serde_json::json!({"session_id": source.native, "prompt_id": prompt,
        "transcript_path": source.path, "tool_use_id": tool_use_id});
    deliver_hook_payload_for_tests(session, kind, &payload, false);
}

#[cfg(any(test, feature = "test-support"))]
pub fn deliver_hook_payload_for_tests(
    session: &str,
    kind: HookEventKind,
    payload: &Value,
    continuing: bool,
) {
    let context::SpawnNonceMarker::Known(nonce) = context::observe_spawn_nonce_marker(session)
    else {
        panic!("{session} has no spawn nonce for its hooks");
    };
    let envelope = context::HookBindingEnvelope {
        context: CapturedContext::Captured(Box::new(
            context::execution_context("claude", &nonce).unwrap(),
        )),
        observed: Default::default(),
    }
    .encode()
    .unwrap();
    super::super::readiness::initialize();
    let mut headers = HeaderMap::new();
    headers.insert(context::BINDING_HEADER, envelope.parse().unwrap());
    headers.insert(
        "x-agentdesk-relay-published-at",
        Utc::now().to_rfc3339().parse().unwrap(),
    );
    note_hook(true, &headers, "claude", &kind, payload, continuing);
}

#[cfg(any(test, feature = "test-support"))]
pub fn bind_source_for_tests(session: &str) {
    let binding = dedupe::runtime_binding_for_tmux_session(session)
        .unwrap_or_else(|| panic!("{session} has no runtime binding to pin"));
    let context::SpawnNonceMarker::Known(nonce) = context::observe_spawn_nonce_marker(session)
    else {
        panic!("{session} has no spawn nonce to pin");
    };
    let channel = context::execution_context("claude", &nonce)
        .unwrap()
        .channel_id;
    let path = std::path::PathBuf::from(binding.relay_output_path());
    let (dev, ino) =
        crate::services::tui_o::shadow::capture::file_identity(&std::fs::metadata(&path).unwrap());
    let pin = binding_events::SourceId {
        session_id: binding.session_id.clone().unwrap(),
        path,
        dev,
        ino,
    };
    let proposal = binding_events::Proposal::for_binding_for_test(
        channel,
        session,
        &binding,
        None,
        binding_events::CauseSource::Launch,
    )
    .unwrap();
    binding_events::record_verified(&proposal, &pin).unwrap();
    if let Err(why) = Source::checked(session, || Some(binding)) {
        panic!("{session} pinned no activity source: {why}");
    }
}
