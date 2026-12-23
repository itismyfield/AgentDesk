use super::*;
use crate::services::claude::herdr_turn::first_input::input_record;
use crate::services::claude::herdr_turn::hold_record::{self, Held, HoldRecord};
use crate::services::claude::herdr_turn::hold_resolve::{
    LivePorts, judge_with, transcript_matches,
};
use crate::services::claude::herdr_turn::input_held;
use crate::services::claude_tui::owner_input;
use crate::services::codex_tui::busy_inject::user_input;
use crate::services::tui_prompt_dedupe::{
    binding_context::{execution_context, herdr_resume},
    binding_events::codex::settled,
};

pub(super) fn record(
    logical: &str,
    nonce: &str,
    prompt: &str,
    source: Option<(&Path, u64)>,
) -> Result<String, String> {
    let held = input_record("codex", logical, nonce, prompt, source, chrono::Utc::now());
    hold_record::write(&held).inspect_err(|_| {
        if owner_input::active() {
            owner_input::vetoed("hold_unavailable");
        }
    })?;
    Ok(held.hold_id)
}

pub(super) fn release_own(logical: &str, nonce: &str, hold_id: &str) {
    with_composer_mutation_lock(logical, || match hold_record::read(nonce) {
        Ok(Some(Held::V2(held))) if held.hold_id != hold_id => {}
        _ => warn_release(logical, release_hold(nonce)),
    });
}

pub(super) fn admit_next(
    turn: &CodexHerdrTurn<'_>,
    runtime: &Handle,
    ports: &dyn CodexHerdrPorts,
    row: &HostedExecution,
) -> Result<Option<HostedExecution>, String> {
    let nonce = row.execution_nonce.as_str();
    if !input_held(nonce)? {
        return Ok(None);
    }
    let logical = turn.owner.logical_key.as_str();
    let target = gate(row)?;
    let receipt = |held: &HoldRecord| match row.state {
        HostedState::Pending => first_prompt_source(held).is_some_and(|source| {
            ports
                .attach(&turn.owner, row, &source, &|| target.execution_confirmed())
                .unwrap_or_else(|error| {
                    tracing::warn!(logical, %error, "herdr turn: delivered codex prompt not bound");
                    false
                })
        }),
        _ if held.transcript.is_empty() => first_prompt_source(held).is_some(),
        _ => in_rollout(held),
    };
    let live = LivePorts {
        target: &target,
        notice: None,
    };
    with_composer_mutation_lock(logical, || {
        judge_with(logical, nonce, &live, &mut None, &receipt)
    })?;
    not_held(nonce)?;
    match row.state {
        HostedState::Pending => current_record(turn, runtime, nonce).map(Some),
        _ => Ok(None),
    }
}

fn first_prompt_source(held: &HoldRecord) -> Option<SourceId> {
    let nonce = held.execution_nonce.as_str();
    let context = execution_context("codex", nonce).ok()?;
    if context.tmux_session != held.logical_key {
        return None;
    }
    let source = settled::read_herdr(context.channel_id?, &held.logical_key, nonce)
        .ok()??
        .source;
    let pinned = HoldRecord {
        transcript: source.path.display().to_string(),
        file: Some((source.dev, source.ino)),
        offset_before: herdr_resume::start_offset(&context, &source).ok()?,
        ..held.clone()
    };
    in_rollout(&pinned).then_some(source)
}

fn in_rollout(held: &HoldRecord) -> bool {
    transcript_matches(held, |line| {
        serde_json::from_str(line)
            .ok()
            .and_then(|row| user_input(&row))
            .is_some_and(|(body, _)| hold_record::sha256_hex(body.as_bytes()) == held.frame_sha256)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_observer_ends_only_its_own_hold() {
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        let first = record("late-observer", "late-nonce", "first", None).unwrap();
        let next = record("late-observer", "late-nonce", "next", None).unwrap();
        release_own("late-observer", "late-nonce", &first);
        assert_eq!(input_held("late-nonce"), Ok(true));
        release_own("late-observer", "late-nonce", &next);
        assert_eq!(input_held("late-nonce"), Ok(false));
    }
}
