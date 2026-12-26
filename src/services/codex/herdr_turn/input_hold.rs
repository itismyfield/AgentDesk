use super::*;
use crate::services::claude::herdr_turn::first_input::{input_record, notice_of};
use crate::services::claude::herdr_turn::hold_record::{self, Held, HoldRecord};
use crate::services::claude::herdr_turn::hold_resolve::{
    LivePorts, RECEIPT, Verdict, judge_with, transcript_matches,
};
use crate::services::claude::herdr_turn::input_held;
use crate::services::claude_tui::owner_input;
use crate::services::codex_tui::busy_inject::{NativeEnd, latest_snapshot, user_input};
use crate::services::tui_prompt_dedupe::{
    binding_context::{execution_context, herdr_resume},
    binding_events::codex::settled,
};

const SETTLE_WAIT: Duration = RECEIPT.saturating_add(Duration::from_secs(1));

#[derive(Debug)]
pub(crate) struct Own {
    record: HoldRecord,
    text: String,
}

struct Unrecorded(Option<Own>);

impl Own {
    pub(super) fn until_recorded(self) -> Box<dyn FnMut(&str) + Send> {
        let mut hold = Unrecorded(Some(self));
        Box::new(move |body| hold.recorded(body))
    }

    pub(super) fn submitted(mut self) -> Self {
        self.record.outcome_at = Some(chrono::Utc::now().to_rfc3339());
        if let Err(error) = hold_record::write(&self.record) {
            tracing::warn!(logical = %self.record.logical_key, %error, "herdr turn: submission not recorded");
        }
        self
    }

    fn release(self) {
        let (logical, nonce) = (&self.record.logical_key, &self.record.execution_nonce);
        with_composer_mutation_lock(logical, || match hold_record::read(nonce) {
            Ok(Some(Held::V2(held))) if held.hold_id != self.record.hold_id => {}
            _ => warn_release(logical, release_hold(nonce)),
        });
    }
}

impl Unrecorded {
    fn recorded(&mut self, body: &str) {
        let body = submitted_text(body);
        if let Some(own) = self.0.take_if(|own| body.contains(&own.text)) {
            own.release();
        }
    }
}

impl Drop for Unrecorded {
    fn drop(&mut self) {
        if let Some(own) = self.0.take() {
            own.release();
        }
    }
}

fn submitted_text(text: &str) -> String {
    let lines = text.replace("\r\n", "\n").replace('\r', "\n");
    lines.trim().to_owned()
}

pub fn capture_codex_start(nonce: &str, source: &Path) -> Option<HerdrTurnStart> {
    use std::os::unix::fs::MetadataExt;
    let (meta, read) = latest_snapshot(source)?;
    Some(HerdrTurnStart {
        execution_nonce: nonce.into(),
        source: source.into(),
        file: Some((meta.dev(), meta.ino())),
        offset: meta.len(),
        prior_turn: read
            .filter(|read| read.end == NativeEnd::Open)
            .and_then(|read| read.turn),
        submitted_at: None,
    })
}

pub(super) fn record(
    logical: &str,
    nonce: &str,
    prompt: &str,
    source: Option<(&Path, u64)>,
) -> Result<Own, String> {
    let text = submitted_text(prompt);
    let record = input_record("codex", logical, nonce, &text, source, chrono::Utc::now());
    hold_record::write(&record).inspect_err(|_| {
        if owner_input::active() {
            owner_input::vetoed("hold_unavailable");
        }
    })?;
    Ok(Own { record, text })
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
    let submitted = matches!(hold_record::read(nonce)?,
        Some(Held::V2(held)) if held.submitted());
    let settles = submitted
        && (row.state == HostedState::Bound || !hook_logged(turn.channel_id, logical, nonce)?);
    let notice = ports
        .hold_notice()
        .filter(|_| settles)
        .map(|post| notice_of(post, nonce));
    let live = LivePorts {
        target: &target,
        notice: notice.as_deref(),
    };
    use std::ops::ControlFlow;
    let judged =
        composer::wait_for(
            turn.cancel.as_deref(),
            SETTLE_WAIT,
            || match with_composer_mutation_lock(logical, || {
                judge_with(logical, nonce, &live, &mut None, &receipt)
            }) {
                Ok(Verdict::Kept) if live.notice.is_some() => ControlFlow::Continue(()),
                verdict => ControlFlow::Break(verdict),
            },
        );
    match judged {
        Ok(verdict) => {
            verdict?;
        }
        Err(composer::WaitStop::Cancelled) => return Err(PROMPT_READY_CANCELLED_ERROR.into()),
        Err(composer::WaitStop::TimedOut) => {}
    }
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
            .is_some_and(|(body, _)| {
                hold_record::sha256_hex(submitted_text(&body).as_bytes()) == held.frame_sha256
            })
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
        first.release();
        assert_eq!(input_held("late-nonce"), Ok(true));
        next.release();
        assert_eq!(input_held("late-nonce"), Ok(false));
    }

    #[test]
    fn a_hold_ends_with_its_text_in_the_record_or_with_its_reader() {
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        let hold = |text| record("recorded", "recorded-nonce", text, None).unwrap();
        let mut held = hold("  next\r\nline ").until_recorded();
        held("another question");
        assert_eq!(input_held("recorded-nonce"), Ok(true));
        held("a draft, next\nline");
        assert_eq!(input_held("recorded-nonce"), Ok(false));
        drop(hold("never recorded").until_recorded());
        assert_eq!(input_held("recorded-nonce"), Ok(false));
    }
}
