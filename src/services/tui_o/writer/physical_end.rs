use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::binding::{BindingEvent, BindingEvents, BindingLog, bound_source};
use super::input_facts::InputFacts;
use super::restart_end::durable_for_binding;
use crate::domain::provider_error::claude_failure;
use crate::services::agent_protocol::claude_record::{ClaudeKind, ClaudeRecord};
use crate::services::claude_tui::hook_server::{EndFailedTurn, FailedStop};
use crate::services::provider::ProviderKind;
use crate::services::tui_o::shadow::capture::{Fingerprint, MAX_PARTIAL_BYTES};
use crate::services::tui_o::shadow::{ShadowProvider, SourceBinding, SourceId};
use crate::services::tui_o::store::restart_end::TurnFailure;

pub(crate) struct Bound {
    binding: SourceBinding,
    event: BindingEvent,
    history: Vec<BindingEvent>,
}

impl Bound {
    pub(crate) fn nonce(&self) -> &str {
        &self.event.execution_nonce
    }
}

pub(crate) fn bound(
    provider: &ProviderKind,
    channel: u64,
    tmux: &str,
) -> Result<Option<Bound>, String> {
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

pub(crate) fn record(root: &Path, bound: Bound, operation: &str) -> Result<bool, String> {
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

enum LastRow {
    Failed(TurnFailure),
    LaterTurn,
    Unwritten,
}

fn last_row(source: &SourceId, len: u64, published_at: DateTime<Utc>) -> Result<LastRow, String> {
    let start = len.saturating_sub(MAX_PARTIAL_BYTES as u64);
    let mut file = File::open(&source.path).map_err(|error| error.to_string())?;
    file.seek(SeekFrom::Start(start))
        .map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    file.take(len - start)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if !bytes.ends_with(b"\n") {
        return Ok(LastRow::Unwritten);
    }
    for line in bytes.split(|byte| *byte == b'\n').rev() {
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let row = ClaudeRecord::new(&value);
        if row.sidechain || !matches!(row.kind, ClaudeKind::User | ClaudeKind::Assistant) {
            continue;
        }
        let Some(at) = value["timestamp"]
            .as_str()
            .and_then(|at| at.parse::<DateTime<Utc>>().ok())
        else {
            return Ok(LastRow::Unwritten);
        };
        if at > published_at {
            return Ok(LastRow::LaterTurn);
        }
        let own = row.session_id() == Some(source.session_id.as_str());
        let failed = own && !row.api_refusal() && claude_failure(&value).is_some();
        return Ok(match failed {
            true => LastRow::Failed(TurnFailure {
                error: value["error"].as_str().map(str::to_owned),
                at,
            }),
            false => LastRow::Unwritten,
        });
    }
    Ok(LastRow::Unwritten)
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

fn record_failure(root: &Path, bound: Bound, stop: FailedStop) -> Result<bool, String> {
    let source = bound.binding.source.clone();
    let snapshot = Fingerprint::path(&source).map_err(|(_, error)| error)?;
    let mut failure = match last_row(&source, snapshot.len, stop.published_at)? {
        LastRow::Failed(failure) => failure,
        LastRow::LaterTurn => return Ok(false),
        LastRow::Unwritten => return Err("failed stop precedes its transcript row".into()),
    };
    failure.error = failure.error.or(stop.error);
    let (facts, event) = bound.facts(root)?;
    let end_id = format!(
        "stop-failure-{}-{}-{}",
        stop.execution_nonce, stop.session_id, snapshot.len
    );
    let Some(prepared) = facts.prepare_physical_end(end_id, &event, &snapshot, None)? else {
        return Ok(false);
    };
    prepared.failed(failure).publish(root).map(|_| true)
}
