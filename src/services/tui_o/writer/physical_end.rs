use std::fs::File;
use std::path::Path;

use chrono::{DateTime, Utc};
use serde_json::Value;
use sha2::Digest;

use super::binding::{BindingEvent, BindingEvents, BindingLog, bound_source};
use super::input_facts::InputFacts;
use super::restart_end::{durable_for_binding, scoped_end};
use crate::services::claude_tui::hook_server::{EndFailedTurn, FailedStop};
use crate::services::provider::ProviderKind;
use crate::services::tui_o::shadow::capture::{
    FileMatch, Fingerprint, file_match, hash_prefix_into, read_at,
};
use crate::services::tui_o::shadow::{ShadowProvider, SourceBinding};
use crate::services::tui_o::store::restart_end::{self, TurnFailure};
use crate::services::tui_prompt_dedupe::binding_context::BindingContext;

pub struct Bound {
    binding: SourceBinding,
    event: BindingEvent,
    history: Vec<BindingEvent>,
}

impl Bound {
    pub fn nonce(&self) -> &str {
        &self.event.execution_nonce
    }

    pub fn session_id(&self) -> &str {
        &self.binding.source.session_id
    }
}

pub fn bound(provider: &ProviderKind, channel: u64, tmux: &str) -> Result<Option<Bound>, String> {
    let shadow = match provider {
        ProviderKind::Claude => ShadowProvider::Claude,
        ProviderKind::Codex => ShadowProvider::Codex,
        _ => return Ok(None),
    };
    let history = BindingLog.binding_history(channel)?;
    let found = history.iter().rev().find_map(|event| {
        let source = bound_source(event)?;
        (event.tmux_session == tmux && event.provider == shadow).then_some((event, source))
    });
    let Some((event, source)) = found else {
        return Ok(None);
    };
    Ok(Some(Bound {
        binding: SourceBinding {
            channel_id: channel,
            provider: shadow,
            source: source.clone(),
        },
        event: event.clone(),
        history,
    }))
}

pub fn record(root: &Path, bound: Bound, operation: &str) -> Result<bool, String> {
    let (facts, event) = bound.facts(root)?;
    facts.record_physical_end(root, format!("effort-{operation}"), &event)
}

impl Bound {
    fn facts(self, root: &Path) -> Result<(InputFacts, BindingEvent), String> {
        let Self {
            binding,
            event,
            history,
        } = self;
        let previous = durable_for_binding(root, &history, &binding, event.seq)?;
        let mut facts = InputFacts::open(binding)?;
        facts.set_restart_ends(previous);
        Ok((facts, event))
    }
}

pub fn prepare_failure(stop: FailedStop) -> Result<Option<EndFailedTurn>, String> {
    let bound = bound(&ProviderKind::Claude, stop.channel, &stop.tmux_session)?;
    let Some(bound) = bound.filter(|bound| {
        bound.nonce() == stop.execution_nonce
            && bound.binding.source.session_id == stop.session_id
            && bound.binding.source.path == stop.transcript
    }) else {
        return Ok(None);
    };
    let root = crate::config::runtime_root().ok_or("runtime root is missing")?;
    Ok(Some(Box::new(move || record_failure(&root, bound, stop))))
}

pub fn failed_opener(
    context: &BindingContext,
    session_id: &str,
    transcript: &Path,
    file: (u64, u64),
) -> Option<u64> {
    let ends = restart_end::read(&crate::config::runtime_root()?, context.channel_id?).ok()?;
    ends.iter()
        .filter(|end| {
            end.failure.is_some()
                && end.execution_nonce == context.execution_nonce
                && end.source.session_id == session_id
                && end.source.path == transcript
                && file_match(&end.source, file) != FileMatch::Other
        })
        .map(|end| end.open_after)
        .max()
}

fn record_failure(root: &Path, bound: Bound, stop: FailedStop) -> Result<bool, String> {
    const UNWRITTEN: &str = "failed stop precedes its input row";
    let binding = bound.binding.clone();
    let snapshot = Fingerprint::path(&binding.source).map_err(|(_, error)| error)?;
    let (mut facts, event) = bound.facts(root)?;
    facts.read_through(snapshot.len)?;
    let (start, end) = facts.last_opener().ok_or(UNWRITTEN)?;
    let file = File::open(&binding.source.path).map_err(|error| error.to_string())?;
    let line = read_at(&file, start, end - start).map_err(|error| error.to_string())?;
    let opener: Value = serde_json::from_slice(&line).map_err(|error| error.to_string())?;
    let asked = opener["timestamp"]
        .as_str()
        .and_then(|at| at.parse::<DateTime<Utc>>().ok());
    if asked.is_some_and(|at| at > stop.published_at) {
        return Ok(false);
    }
    let window = facts.open_window();
    let named = opener["promptId"].as_str().zip(stop.prompt_id.as_deref());
    if !named.map_or(window.is_some(), |(own, stopped)| own == stopped) {
        return Err(UNWRITTEN.into());
    }
    let Some((open_after, native_turn_id)) =
        window.filter(|(open_after, _)| asked.is_some() && !facts.failure_recorded(*open_after))
    else {
        return Ok(false);
    };
    let (prefix, _) =
        hash_prefix_into(&file, open_after, &mut ()).map_err(|error| error.to_string())?;
    let mut end = scoped_end(
        &binding,
        &event,
        format!(
            "stop-failure-{}-{}-{open_after}",
            stop.execution_nonce, stop.session_id
        ),
        (open_after, hex::encode(prefix.finalize())),
        (open_after, native_turn_id),
    )?;
    end.failure = Some(TurnFailure { error: stop.error });
    restart_end::append(root, &end).map(|_| true)
}
