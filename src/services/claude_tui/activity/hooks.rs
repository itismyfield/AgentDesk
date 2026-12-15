//! HTTP ingress supplies original envelope evidence after source admission and local Stop handling.
use super::{Source, entry, fold, installable, ledger, read_source};
use crate::services::claude_tui::hook_server::HookEventKind;
use crate::services::tui_prompt_dedupe::binding_context::{self as context, CapturedContext};
#[cfg(any(test, feature = "test-support"))]
use crate::services::tui_prompt_dedupe::{self as dedupe, binding_events};
use axum::http::HeaderMap;
use chrono::{DateTime, Utc};
use serde_json::Value;

#[cfg(unix)]
pub fn recorded_idle(
    context: &crate::services::tui_prompt_dedupe::binding_context::BindingContext,
    pin: &crate::services::tui_prompt_dedupe::binding_events::SourceId,
) -> bool {
    super::recorded_idle_from(|| Source::recorded(context, pin))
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
    let Some(source) = Source::current(&ctx.tmux_session) else {
        return;
    };
    if source.nonce != ctx.execution_nonce
        || at < source.visit
        || payload["session_id"].as_str() != Some(&source.native)
        || payload["transcript_path"]
            .as_str()
            .map(std::path::Path::new)
            != Some(source.path.as_path())
        || ((payload["agent_id"].is_string() || payload["agent_transcript_path"].is_string())
            && *kind != HookEventKind::SubagentStop)
    {
        return;
    }
    super::poll::start();
    let Some(mut frame) = read_source(&source) else {
        return;
    };
    if !matches!(
        kind,
        HookEventKind::PreToolUse | HookEventKind::PostToolUse | HookEventKind::SubagentStop
    ) && frame.caught_up()
        && frame.turn.as_ref().is_some_and(|turn| {
            at < turn.at
                || payload["prompt_id"]
                    .as_str()
                    .is_some_and(|id| Some(id) != turn.prompt.as_deref())
        })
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
    let Some(entry) = entry(&mut state, &source) else {
        return;
    };
    if !installable(entry, &source, &frame) {
        return;
    }
    let before = entry.clone();
    fold(entry, &frame);
    if !entry.tainted {
        match kind {
            HookEventKind::Stop => {
                if continuing || (frame.caught_up() && frame.terminal == 0) {
                    entry.continuation = frame.stamp.len;
                }
                if !continuing {
                    entry.prompted = None;
                }
            }
            HookEventKind::UserPromptSubmit => entry.prompted = Some(frame.stamp.len),
            _ => {}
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
    let context::SpawnNonceMarker::Known(nonce) = context::observe_spawn_nonce_marker(session)
    else {
        panic!("{session} has no spawn nonce for its hooks");
    };
    let source = Source::checked(session, || {
        dedupe::runtime_binding_for_tmux_session(session)
    })
    .unwrap_or_else(|why| panic!("{session} has no bound activity source for its hooks: {why}"));
    let envelope = context::HookBindingEnvelope {
        context: CapturedContext::Captured(Box::new(
            context::execution_context("claude", &nonce).unwrap(),
        )),
        observed: Default::default(),
    }
    .encode()
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(context::BINDING_HEADER, envelope.parse().unwrap());
    headers.insert(
        "x-agentdesk-relay-published-at",
        Utc::now().to_rfc3339().parse().unwrap(),
    );
    let payload = serde_json::json!({"session_id": source.native,
        "transcript_path": source.path, "tool_use_id": tool_use_id});
    note_hook(true, &headers, "claude", &kind, &payload, false);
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
