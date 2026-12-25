//! HTTP ingress supplies original envelope evidence after source admission and local Stop handling.
use super::{Ledger, SOURCE_LIMIT, Source, entry, fold, installable, ledger, read_source};
use crate::services::claude_tui::hook_server::HookEventKind;
#[cfg(any(test, feature = "test-support"))]
use crate::services::tui_prompt_dedupe::{
    self as dedupe,
    binding_context::{self as context, CapturedContext},
    binding_events,
};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Default, PartialEq, Eq)]
pub struct BashDurations(Arc<BTreeMap<String, Option<u64>>>);

impl BashDurations {
    pub fn observe_post(&mut self, payload: &Value) {
        if payload["hook_event_name"] != "PostToolUse"
            || payload["tool_name"] != "Bash"
            || payload["tool_input"]["run_in_background"] == true
            || !payload["tool_response"]["backgroundTaskId"].is_null()
        {
            return;
        }
        let Some(id) = payload["tool_use_id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 128)
        else {
            return;
        };
        let Some(ms) = payload["duration_ms"].as_u64() else {
            return;
        };
        if self.0.len() < 512 || self.0.contains_key(id) {
            Arc::make_mut(&mut self.0)
                .entry(id.into())
                .and_modify(|old| {
                    if *old != Some(ms) {
                        *old = None;
                    }
                })
                .or_insert(Some(ms));
        }
    }

    pub fn get(&self, id: &str) -> Option<Option<u64>> {
        self.0.get(id).copied()
    }

    pub fn for_run(session: &str, path: &Path, file: [u64; 2], run: u64) -> Self {
        let state = ledger();
        let mut owners = state.entries.iter().filter(|(pinned, _)| {
            pinned.native == session
                && pinned.path == path
                && [pinned.file.0, pinned.file.1] == file
        });
        match (owners.next(), owners.next()) {
            (Some((_, entry)), None) if !entry.tainted => {
                entry.bash_durations.get(&run).cloned().unwrap_or_default()
            }
            _ => Self::default(),
        }
    }
}

#[derive(Clone)]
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

    pub(super) fn matches(&self, source: &Source, at: DateTime<Utc>, prompt: Option<&str>) -> bool {
        self.names(source) && at >= source.visit && prompt == Some(self.id.as_str())
    }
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

pub(in crate::services::claude_tui) fn observe_hook<'a>(
    session: &'a str,
    (nonce, channel, native, path): (&str, u64, &str, &Path),
    kind: &HookEventKind,
    payload: &Value,
    at: DateTime<Utc>,
    after_startup: bool,
    continuing: bool,
) -> Option<impl FnOnce() + use<'a>> {
    let source = Source::current(session);
    if source.as_ref().is_some_and(|source| {
        source.nonce != nonce
            || at < source.visit
            || native != source.native
            || path != source.path.as_path()
    }) || ((payload["agent_id"].is_string() || payload["agent_transcript_path"].is_string())
        && *kind != HookEventKind::SubagentStop)
    {
        return None;
    }
    super::poll::start();
    let stop = matches!(kind, HookEventKind::Stop | HookEventKind::StopFailure);
    let final_stop = stop && !continuing;
    let prompt_id = payload["prompt_id"].as_str();
    if *kind == HookEventKind::UserPromptSubmit || (final_stop && source.is_none()) {
        let id = prompt_id.filter(|id| after_startup && !id.is_empty())?;
        let prompt = Prompt {
            nonce: nonce.into(),
            channel,
            native: native.into(),
            path: path.to_owned(),
            file: source.as_ref().map(|source| source.file),
            id: id.into(),
            at,
            stopped: final_stop,
        };
        let Some(source) = source.as_ref() else {
            return Some(move || remember_prompt(session, None, prompt));
        };
        remember_prompt(session, Some(source), prompt);
    }
    let source = source?;
    let mut frame = read_source(&source)?;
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
        return None;
    }
    if *kind == HookEventKind::SubagentStop {
        frame.children.stop(&source, payload, at);
    }
    let mut state = ledger();
    if Source::current(&source.session).as_ref() != Some(&source) {
        return None;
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
        return None;
    }
    let entry = entry(entries, &source)?;
    if !installable(entry, &source, &frame) {
        return None;
    }
    if stop && continuing {
        frame.continued = frame.stamp.len;
    }
    let before = entry.clone();
    fold(entry, pending_prompts, &source, &frame);
    if !entry.tainted {
        if stop {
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
            let finished = *kind == HookEventKind::PostToolUse;
            entry.tools.record(&frame, id, at, finished, prompt_id);
        }
    }
    entry.tools.reconcile(&frame);
    if *entry != before {
        entry.revision += 1;
        super::poll::CHANGED.notify_one();
    }
    if !entry.tainted
        && *kind == HookEventKind::PostToolUse
        && frame.caught_up()
        && let Some(turn) = &frame.turn
        && at >= turn.at
        && prompt_id.is_some()
        && prompt_id == turn.prompt.as_deref()
        && payload["tool_name"] == "Bash"
    {
        entry
            .bash_durations
            .entry(turn.floor)
            .or_default()
            .observe_post(payload);
        if entry.bash_durations.len() > 2 {
            entry.bash_durations.pop_first();
        }
    }
    None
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
    let captured = context::execution_context("claude", &nonce).unwrap();
    deliver_hook_with_context_for_tests(captured, kind, payload, continuing);
}

#[cfg(any(test, feature = "test-support"))]
pub fn deliver_hook_with_context_for_tests(
    captured: context::BindingContext,
    kind: HookEventKind,
    payload: &Value,
    continuing: bool,
) {
    let envelope = context::HookBindingEnvelope {
        context: CapturedContext::Captured(Box::new(captured)),
        observed: Default::default(),
    }
    .encode()
    .unwrap();
    super::super::readiness::initialize();
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(context::BINDING_HEADER, envelope.parse().unwrap());
    headers.insert(
        "x-agentdesk-relay-published-at",
        Utc::now().to_rfc3339().parse().unwrap(),
    );
    super::super::hook_server::note_claude_activity(&headers, &kind, payload, continuing);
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
    let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(
        &crate::services::tui_o::shadow::capture::stat::path(&path).unwrap(),
    );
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
