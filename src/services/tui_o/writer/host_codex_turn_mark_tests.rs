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

#[test]
fn a_later_admission_wins_when_binding_reads_publish_in_reverse_order() {
    const CODEX: u64 = 61_858;
    let candidate = Candidate::reserved_late_for_test();
    let mut later = None;
    candidate.mark_turn_admitted(CODEX, || {
        assert!(!candidate.locked_for_test());
        assert!(candidate.mark_turn_admitted(CODEX, || Ok(20)));
        later = candidate.turn_mark();
        Ok(10)
    });
    let mark = candidate.turn_mark().unwrap();
    assert_eq!(
        mark.seq, 20,
        "the older binding read cannot overwrite the later admission"
    );
    assert_eq!(mark.order, later.unwrap().order);
    assert!(!candidate.mark_turn_admitted(CODEX, || {
        assert!(candidate.mark_turn_admitted(CODEX, || Ok(30)));
        Err("an older read failed after a later admission".into())
    }));
    assert_eq!(candidate.turn_mark().unwrap().seq, 30);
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
