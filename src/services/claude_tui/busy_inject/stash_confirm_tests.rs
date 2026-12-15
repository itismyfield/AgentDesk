//! Transcript receipt checks after a sent paste.

use super::*;

/// Windows short enough for a test; found evidence returns at once.
const CONFIRM: Timing = Timing {
    lock_retries: FAST.lock_retries,
    settle: Duration::ZERO,
    confirm_window: Duration::from_millis(300),
    confirm_poll: Duration::from_millis(20),
};

const LONG: &str = "첫 줄\n둘째 줄\n셋째 줄";

/// Submits `text`, runs `between`, then confirms; `park` lets a visible draft be parked.
fn submit(tui: &Tui, park: bool, between: impl FnOnce()) -> (Outcome, Result<(), ReceiptError>) {
    let session = tui.session();
    let pane = BusyTarget::with_program(
        &session,
        crate::services::platform::tmux::session_identity_tests::managed_fixture_program(
            tui.dir.path().join("tmux"),
        ),
    )
    .expect("managed scripted pane");
    let nonce = tui.next_nonce();
    let request = Request {
        session: &session,
        transcript: &tui.transcript,
        source: "iMessage",
        author: "200",
        name: "ann",
        nonce: &nonce,
        text: LONG,
    };
    let report = super::super::submit::inject_gated_with(
        &pane,
        &request,
        &CONFIRM,
        listed(park),
        Policy::BUSY_ONLY,
    );
    between();
    (report.outcome, confirm(&request, &report, &CONFIRM))
}

fn folded(draft: &str) -> Tui {
    let tui = Tui::new(draft);
    tui.put("fold", "");
    tui
}

const MISSING: (Outcome, Result<(), ReceiptError>) =
    (Outcome::Injected, Err(ReceiptError::NotObserved));

#[test]
fn one_paste_and_enter_confirm_the_exact_written_frame_without_another_capture() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let tui = folded("");
    let result = submit(&tui, false, || {});
    assert_eq!(tui.applied(), ["paste", "Enter"]);
    assert_eq!(tui.get("cap.n").as_deref(), Some("1\n"));
    let records = tui.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records.first(), tui.get("buffer").as_ref());
    assert_eq!(result, (Outcome::Injected, Ok(())));
}

/// An ignored Enter produces no receipt and sends no further key.
#[test]
fn an_ignored_enter_expires_without_another_key() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    for fold in [true, false] {
        let tui = if fold { folded("") } else { Tui::new("") };
        tui.put("drop.Enter", "1");
        assert_eq!(submit(&tui, false, || {}), MISSING, "fold={fold}");
        assert_eq!(tui.applied(), ["paste", "Enter"], "fold={fold}");
        assert!(tui.records().is_empty(), "fold={fold}");
    }
}

/// A parked draft that a late first Enter would hand back, a draft already handed back, and a
/// draft the paste went behind each keep the second Enter off.
#[test]
fn a_person_draft_never_takes_the_finishing_enter() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let draft = "사람 초안";
    for (case, park, fault) in [
        ("parked", true, "drop.Enter"),
        ("handed back", true, "mute"),
        ("behind", false, "drop.Enter"),
    ] {
        let tui = if park { folded(draft) } else { Tui::new(draft) };
        tui.put("attached", "4");
        tui.put(fault, "1");
        assert_eq!(submit(&tui, park, || {}), MISSING, "{case}");
        let keys = if park {
            vec!["C-s", "paste", "Enter"]
        } else {
            vec!["paste", "Enter"]
        };
        assert_eq!(tui.applied(), keys, "{case}");
        assert!(tui.records().is_empty(), "{case}");
    }
}

/// A late record or a staged capture-only record cannot confirm the write.
#[test]
fn a_late_or_lost_record_takes_no_second_enter() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    for (case, fault) in [("late", "late"), ("lost", "mute"), ("shown", "drop.Enter")] {
        let tui = folded("");
        tui.put(fault, "1");
        let stage = || {
            if case == "shown" {
                let record = serde_json::json!({"type": "queue-operation",
                    "operation": "enqueue", "content": tui.get("buffer").unwrap()});
                tui.put("late.rec", &format!("{record}\n"));
            }
        };
        assert_eq!(submit(&tui, false, stage), MISSING, "{case}");
        assert_eq!(tui.applied(), ["paste", "Enter"], "{case}");
        assert_eq!(tui.get("cap.n").as_deref(), Some("1\n"));
    }
}
