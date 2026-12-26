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
use crate::services::tui_prompt_dedupe::binding_context::{
    BindingContext, SpawnNonceMarker, observe_spawn_nonce_marker,
};
use crate::services::tui_prompt_dedupe::binding_events;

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
    pub fn answering(self, root: &Path) -> Result<bool, String> {
        let len = Fingerprint::path(&self.binding.source)
            .map_err(|(_, error)| error)?
            .len;
        let (mut facts, _) = self.facts(root)?;
        while let Err(error) = facts.read_through(len) {
            let resume = facts.resume_point().ok_or(error)?;
            facts = InputFacts::resume(facts.binding().clone(), resume)?;
        }
        Ok(facts.model_turn_open())
    }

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

fn current_failure_binding(bound: &SourceBinding, stop: &FailedStop) -> Result<bool, String> {
    let (pin, history) = binding_events::claude_history(
        stop.channel,
        &stop.tmux_session,
        Some(&stop.execution_nonce),
    )
    .map_err(|error| error.to_string())?;
    Ok(matches!(observe_spawn_nonce_marker(&stop.tmux_session),
        SpawnNonceMarker::Known(nonce) if nonce == stop.execution_nonce)
        && pin.as_ref() == Some(&bound.source)
        && history.complete
        && history.awaiting.is_none()
        && history.current.is_some_and(|visit| {
            visit.pin.as_ref() == pin.as_ref()
                && stop.published_at >= visit.since.unwrap_or(visit.seen)
        }))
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
    if !current_failure_binding(&bound.binding, &stop)? {
        return Ok(None);
    }
    let root = crate::config::runtime_root().ok_or("runtime root is missing")?;
    Ok(Some(Box::new(move || record_failure(&root, bound, stop))))
}

pub fn failed_opener(
    context: &BindingContext,
    session_id: &str,
    transcript: &Path,
    file: (u64, u64),
) -> Option<u64> {
    let ends =
        restart_end::read_durable(&crate::config::runtime_root()?, context.channel_id?).ok()?;
    ends.iter()
        .filter(|end| {
            end.failure.is_some()
                && end.execution_nonce == context.execution_nonce
                && end.source.session_id == session_id
                && end.source.path == transcript
                && file_match(&end.source, file) != FileMatch::Other
        })
        .max_by_key(|end| end.cutoff)
        .filter(|end| restart_end::checked_snapshot(end, 0).is_ok_and(|(_, tail)| tail.is_none()))
        .map(|end| end.cutoff)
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
    let row = crate::services::agent_protocol::claude_record::ClaudeRecord::new(&opener);
    if !row.root_prompt()
        || row.session_id() != Some(stop.session_id.as_str())
        || opener["promptId"].as_str() != Some(stop.prompt_id.as_str())
    {
        return Err(UNWRITTEN.into());
    }
    let Some((open_after, native_turn_id)) = facts.open_window().filter(|(open_after, native)| {
        *open_after <= end
            && native.is_some()
            && asked.is_some()
            && opener["uuid"]
                .as_str()
                .is_some_and(|id| !id.trim().is_empty())
            && !facts.failure_recorded(end)
    }) else {
        return Ok(false);
    };
    let (prefix, _) = hash_prefix_into(&file, end, &mut ()).map_err(|error| error.to_string())?;
    let mut end = scoped_end(
        &binding,
        &event,
        format!(
            "stop-failure-{}-{}-{end}",
            stop.execution_nonce, stop.session_id
        ),
        (end, hex::encode(prefix.finalize())),
        (open_after, native_turn_id),
    )?;
    if !current_failure_binding(&binding, &stop)? {
        return Ok(false);
    }
    end.failure = Some(TurnFailure { error: stop.error });
    match restart_end::append_observed(root, &end, Some(&snapshot))? {
        restart_end::Appended::Durable => Ok(true),
        restart_end::Appended::PublishedUnsynced(error) => Err(error),
    }
}
