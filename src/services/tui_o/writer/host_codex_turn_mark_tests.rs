//! A fresh turn's admission boundary excludes older Legacy sends without excluding its own sends.

use super::*;
use crate::services::provider::ProviderKind;
use crate::services::tui_o::channel_policy::Candidate;
use crate::services::tui_o::writer::binding::BindingEvents;

fn candidate(channel: u64) -> Candidate {
    test_override::with_channels(|boot| boot.unwrap().candidate(channel).unwrap().clone())
}

fn binding_seq(channel: u64) -> Result<u64, String> {
    ChannelBindingLog::new(channel, ShadowProvider::Codex)
        .binding_events_since(channel, 0)
        .map(|events| events.last().map_or(0, |event| event.seq))
}

fn mark(channel: u64) -> Candidate {
    let candidate = candidate(channel);
    assert!(candidate.mark_turn_admitted(channel, || binding_seq(channel)));
    candidate
}

/// Runs ready host work without advancing the paused clock through its retry timers.
async fn ready_work() {
    for _ in 0..24 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn r1_fresh_turn_mark_excludes_a_completed_previous_turn_body() {
    const CODEX: u64 = 61_850;
    let Takeover {
        harness,
        io,
        tasks: _tasks,
        _reserved,
    } = hosted_over_old(CODEX).await;
    let previous = candidate(CODEX).claim_body(CODEX);
    assert!(!previous.owned);
    drop(previous);
    let candidate = mark(CODEX);
    assert_eq!(candidate.turn_mark().unwrap().sends, (1, 1));

    let (path, source) = rollout(&harness, "fresh-turn.jsonl", &prompted("s-codex"));
    bind_late(CODEX, &path);
    ready_work().await;
    assert_eq!(
        adoption(CODEX),
        Adoption::Committed,
        "{:?}",
        io.alarms.halted()
    );
    assert_eq!(init_sources(&harness, CODEX), [(source, 0)]);
    assert!(candidate.claim_body(CODEX).send.is_none());
}

#[tokio::test(start_paused = true)]
async fn r2_a_body_started_after_the_turn_mark_still_skips_the_rollout() {
    const CODEX: u64 = 61_851;
    let Takeover {
        harness,
        io: _io,
        tasks: _tasks,
        _reserved,
    } = hosted_over_old(CODEX).await;
    let candidate = mark(CODEX);
    let admitted = candidate.turn_mark().unwrap();
    let same_turn = candidate.claim_body(CODEX);
    assert!(!same_turn.owned);
    drop(same_turn);
    assert_eq!(candidate.turn_mark().unwrap().sends, admitted.sends);

    let (path, _) = rollout(&harness, "same-turn.jsonl", &prompted("s-codex"));
    bind_late(CODEX, &path);
    ready_work().await;
    assert_eq!(adoption(CODEX), Adoption::Deferred);
    assert!(!harness.store.has_channel_dir(CODEX));
    assert!(
        !candidate.claim_body(CODEX).owned,
        "Legacy retains the turn"
    );
}

struct ClaimLog(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for ClaimLog {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
