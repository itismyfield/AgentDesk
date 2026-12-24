use super::*;
use crate::services::claude::herdr_turn::hold_record::{CleanupPhase, UnsentProof, read, write};
use crate::services::claude_tui::host_input::InputRefusal;
use std::cell::{Cell, RefCell};

const FRAME: &str = "[User: a] hold me";

#[derive(Default)]
struct Fake {
    unconfirmed: bool,
    notices: RefCell<Vec<String>>,
    fail: Cell<bool>,
    clears: Cell<usize>,
    refused_clears: Cell<usize>,
}

impl Ports for Fake {
    fn confirmed(&self) -> bool {
        !self.unconfirmed
    }

    fn clear(&self) -> InputRun {
        self.clears.set(self.clears.get() + 1);
        match self.refused_clears.get() {
            0 => InputRun::Applied,
            left => {
                self.refused_clears.set(left - 1);
                InputRun::Refused(InputRefusal::Unknown)
            }
        }
    }

    fn notice(&self, hold: &str) -> Result<i64, String> {
        if self.fail.get() {
            return Err("outbox down".into());
        }
        self.notices.borrow_mut().push(hold.into());
        Ok(1)
    }
}

/// A hold whose write recorded `outcome` an hour ago, so every window has passed.
fn hold(nonce: &str, outcome: SendOutcome, transcript: &std::path::Path) -> HoldRecord {
    let ago = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    let proof = match outcome {
        SendOutcome::InFlight | SendOutcome::EnterSendFailed => UnsentProof::None,
        _ => UnsentProof::SendOutcome,
    };
    HoldRecord {
        schema: 2,
        recorded_at: ago.clone(),
        provider: "claude".into(),
        logical_key: "hold-session".into(),
        execution_nonce: nonce.into(),
        hold_id: format!("{nonce}-hold"),
        frame_sha256: hold_record::sha256_hex(FRAME.as_bytes()),
        transcript: transcript.display().to_string(),
        file: None,
        offset_before: 0,
        started_at: ago.clone(),
        send_outcome: outcome,
        outcome_at: (outcome != SendOutcome::InFlight).then_some(ago),
        unsent_proof: proof,
        cleanup_phase: CleanupPhase::None,
        cleanup_at: None,
        reservation: None,
        unclear_passes: 0,
        notice_intent_at: None,
        notice_enqueued_at: None,
    }
}

fn question_answer_record(text: &str) -> String {
    serde_json::json!({"type":"user","uuid":"a1","isSidechain":false,
        "message":{"role":"user","content":[
            {"type":"tool_result","tool_use_id":"ask","content":"answered"}]},
        "toolUseResult":{"answers":{"Which way?":text}}})
    .to_string()
        + "\n"
}

fn user_record(text: &str) -> String {
    serde_json::json!({"type":"user","message":{"role":"user","content":text}}).to_string() + "\n"
}

#[test]
fn claude_hold_settles_only_on_current_transcript_receipt() {
    use crate::services::claude_tui::source_verify::boot_time_for_tests;
    use std::os::unix::fs::MetadataExt;
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let boot = chrono::Utc::now() - chrono::Duration::minutes(30);
    let _boot = boot_time_for_tests(Some(boot));
    for (nonce, frame, delivery) in [
        ("digest", FRAME, true),
        ("question-answer", FRAME, true),
        ("previous-offset", "", false),
        ("different-frame", "[User: b] another frame", false),
        ("reboot", FRAME, true),
        ("same-boot", FRAME, false),
        ("other-inode", FRAME, false),
    ] {
        let path = root.path().join(format!("{nonce}.jsonl"));
        let previous = user_record(FRAME);
        let transcript = if frame.is_empty() {
            previous.clone()
        } else {
            let record = match nonce {
                "question-answer" => question_answer_record(frame),
                _ => user_record(frame),
            };
            format!("{previous}{record}")
        };
        std::fs::write(&path, transcript).unwrap();
        let mut record = hold(nonce, SendOutcome::InFlight, &path);
        let meta = std::fs::metadata(&path).unwrap();
        record.offset_before = previous.len() as u64;
        record.file = Some(match nonce {
            "reboot" | "same-boot" => (meta.dev() ^ 1, meta.ino()),
            "other-inode" => (meta.dev() ^ 1, meta.ino() ^ 1),
            _ => (meta.dev(), meta.ino()),
        });
        if nonce == "same-boot" {
            record.recorded_at = (boot + chrono::Duration::seconds(1)).to_rfc3339();
        }
        write(&record).unwrap();
        let fake = Fake::default();
        let expected = if delivery {
            Disposition::Delivered
        } else {
            Disposition::Undelivered
        };
        assert_eq!(
            resolve("hold-session", nonce, &fake),
            Ok(Verdict::Clear(Some(expected))),
            "{nonce}"
        );
        assert_eq!(read(nonce), Ok(None), "{nonce}");
        assert_eq!(
            fake.notices.borrow().len(),
            usize::from(!delivery),
            "{nonce}"
        );
    }
}

#[test]
fn claude_hold_receipt_expiry_requires_one_retention_notice() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let log = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(Mutex::new(log.reopen().unwrap()))
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let path = root.path().join("transcript.jsonl");
    std::fs::write(&path, "").unwrap();
    let fresh = HoldRecord {
        recorded_at: now(),
        ..hold("fresh", SendOutcome::InFlight, &path)
    };
    write(&fresh).unwrap();
    let fake = Fake::default();
    let mut seen = None;
    assert_eq!(
        judge("hold-session", "fresh", &fake, &mut seen),
        Ok(Verdict::Kept)
    );
    assert!(fake.notices.borrow().is_empty());
    let mut wake = watch("fresh".into(), seen);
    assert_eq!(wake(), Screen::Unknown);
    std::fs::write(&path, user_record(FRAME)).unwrap();
    assert_eq!(wake(), Screen::Ready);
    assert_eq!(
        resolve("hold-session", "fresh", &fake),
        Ok(Verdict::Clear(Some(Disposition::Delivered)))
    );

    let mut expired = hold("expired", SendOutcome::InFlight, &path);
    expired.offset_before = std::fs::metadata(&path).unwrap().len();
    write(&expired).unwrap();
    fake.fail.set(true);
    assert_eq!(resolve("hold-session", "expired", &fake), Ok(Verdict::Kept));
    let Some(Held::V2(pending)) = read("expired").unwrap() else {
        panic!("hold lost before notice")
    };
    assert!(pending.notice_intent_at.is_some() && pending.notice_enqueued_at.is_none());
    fake.fail.set(false);
    assert_eq!(
        resolve("hold-session", "expired", &fake),
        Ok(Verdict::Clear(Some(Disposition::Undelivered)))
    );
    assert_eq!(read("expired"), Ok(None));
    assert_eq!(
        resolve("hold-session", "expired", &fake),
        Ok(Verdict::Clear(None))
    );
    assert_eq!(*fake.notices.borrow(), [expired.hold_id]);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), user_record(FRAME));
    assert_eq!(
        std::fs::read_to_string(log.path())
            .unwrap()
            .matches("input hold still in flight")
            .count(),
        1
    );
}

#[test]
fn busy_inject_applied_then_resolve_releases_on_digest_receipt() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let path = root.path().join("busy.jsonl");
    std::fs::write(&path, user_record(FRAME)).unwrap();
    write(&hold("busy", SendOutcome::EnterSendFailed, &path)).unwrap();
    after_busy("hold-session", "busy", &Fake::default());
    assert_eq!(read("busy"), Ok(None));
}

#[test]
fn busy_inject_judges_only_its_own_execution_hold() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    write(&hold("orphan", SendOutcome::EnterRefused, root.path())).unwrap();
    let before = read("orphan").unwrap();
    after_busy("hold-session", "successor", &Fake::default());
    assert_eq!(read("orphan").unwrap(), before);
}

/// A scan that read a long in-flight hold before a pass warned and released it logs nothing more.
#[test]
fn claude_hold_scan_after_a_releasing_pass_warns_once() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let log = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(Mutex::new(log.reopen().unwrap()))
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let path = root.path().join("transcript.jsonl");
    std::fs::write(&path, "").unwrap();
    write(&hold("raced", SendOutcome::InFlight, &path)).unwrap();
    let Ok(Some(Held::V2(scanned))) = read("raced") else {
        panic!("no hold to scan")
    };
    assert_eq!(
        resolve("hold-session", "raced", &Fake::default()),
        Ok(Verdict::Clear(Some(Disposition::Undelivered)))
    );
    warn_scanned(&scanned);
    let warned = std::fs::read_to_string(log.path()).unwrap();
    assert_eq!(
        warned.matches("input hold still in flight").count(),
        1,
        "{warned}"
    );
}

#[test]
fn hold_resolve_enter_refused_from_real_reserve_clears_paste_settles_reservation_next_input_submits_once()
 {
    use crate::services::claude::herdr_turn::composer::when_idle;
    use crate::services::claude_tui::host_input::InputRun;
    use crate::services::claude_tui::readiness;
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let path = root.path().join("turn.jsonl");
    let other_path = root.path().join("other.jsonl");
    readiness::test_support::pre_source("hold-session", &path);
    readiness::test_support::pre_source("other-session", &other_path);
    let reserve = |session, path: &std::path::Path| {
        readiness::observe(session, Some(path)).and_then(readiness::reserve)
    };
    let other = reserve("other-session", &other_path).unwrap();
    let record = hold("reserved", SendOutcome::EnterRefused, &path);
    write(&record).unwrap();
    entrust(&record.hold_id, reserve("hold-session", &path).unwrap());
    assert!(reserve("hold-session", &path).is_none());
    let ports = Fake::default();
    assert_eq!(
        resolve("hold-session", "reserved", &ports),
        Ok(Verdict::Clear(Some(Disposition::Undelivered)))
    );
    assert!(other.current());
    let sends = Cell::new(0);
    assert_eq!(
        when_idle("hold-session", &path, None, || {
            sends.set(sends.get() + 1);
            InputRun::Applied
        }),
        InputRun::Applied
    );
    assert_eq!(sends.get(), 1);
    assert_eq!(ports.clears.get(), 1);
}

// `herdr status` keeps showing the phase an earlier resolve left in a hold.
#[test]
fn status_reports_the_cleanup_phase_an_earlier_resolve_recorded() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let path = root.path().join("phase.jsonl");
    for (nonce, phase, shown) in [
        ("phase-clearing", CleanupPhase::Clearing, "clearing"),
        ("phase-cleared", CleanupPhase::Cleared, "cleared"),
    ] {
        let mut record = hold(nonce, SendOutcome::InFlight, &path);
        record.cleanup_phase = phase;
        write(&record).unwrap();
        let summary = hold_record::summary(nonce).unwrap();
        assert_eq!(summary["cleanup_phase"], shown, "{nonce}");
    }
}

#[test]
fn an_expired_hold_ends_only_after_the_composer_was_emptied() {
    use crate::services::claude::herdr_turn::composer::when_idle;
    use crate::services::claude_tui::readiness;
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let path = root.path().join("turn.jsonl");
    readiness::test_support::pre_source("hold-session", &path);
    let record = hold("left", SendOutcome::EnterRefused, &path);
    write(&record).unwrap();
    let reserved = readiness::observe("hold-session", Some(&path)).and_then(readiness::reserve);
    entrust(&record.hold_id, reserved.unwrap());
    let ports = Fake {
        refused_clears: Cell::new(1),
        ..Fake::default()
    };
    assert_eq!(resolve("hold-session", "left", &ports), Ok(Verdict::Kept));
    assert!(read("left").unwrap().is_some());
    assert_eq!(
        resolve("hold-session", "left", &ports),
        Ok(Verdict::Clear(Some(Disposition::Undelivered)))
    );
    assert_eq!(ports.clears.get(), 2);
    assert_eq!(read("left"), Ok(None));
    assert_eq!(
        *ports.notices.borrow(),
        std::slice::from_ref(&record.hold_id)
    );
    let sends = Cell::new(0);
    let run = when_idle("hold-session", &path, None, || {
        sends.set(sends.get() + 1);
        InputRun::Applied
    });
    assert_eq!((run, sends.get()), (InputRun::Applied, 1));

    let mut entered = hold("entered", SendOutcome::InFlight, &path);
    entered.outcome_at = Some(entered.recorded_at.clone());
    write(&entered).unwrap();
    let ports = Fake::default();
    assert_eq!(
        resolve("hold-session", "entered", &ports),
        Ok(Verdict::Clear(Some(Disposition::Undelivered)))
    );
    assert_eq!(ports.clears.get(), 0);
}
