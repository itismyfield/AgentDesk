//! A fresh turn's admission boundary excludes older Legacy sends without excluding its own sends.

use super::*;
use crate::services::tui_o::channel_policy::Candidate;
use crate::services::tui_o::writer::binding::BindingEvents;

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
