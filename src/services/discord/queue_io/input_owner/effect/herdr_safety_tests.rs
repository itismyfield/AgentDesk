use super::*;

fn no_replay(attempt: &SafetyAttempt) {
    let snapshot = &attempt.first.2;
    assert_eq!(snapshot["head_injection"]["phase"], "unknown", "{snapshot}");
    assert_eq!(snapshot["retained_inputs"], json!([]), "{snapshot}");
    let recovered = attempt.restarted.as_ref().expect("owner was restarted");
    assert!(
        recovered["items"].as_array().unwrap().is_empty(),
        "{recovered}"
    );
    assert!(recovered["head_injection"].is_null(), "{recovered}");
    assert_eq!(
        recovered["retained_inputs"].as_array().unwrap().len(),
        1,
        "{recovered}"
    );
    assert_eq!(
        attempt.retry_leaves, 0,
        "restart and deadline never replay the input"
    );
}

#[test]
fn owner_herdr_replaced_pin_after_paste_sends_no_enter_and_never_replays() {
    let attempted = attempt_case(
        8_114_703,
        false,
        None,
        busy_screen(),
        FaultCase::PinAfterPaste,
    );
    let (rig, completion, snapshot, nonce) = &attempted.first;
    assert_eq!(
        completion,
        &Completion::WriteUncertain("enter_failed".into()),
        "{snapshot}"
    );
    let sends = rig.sends();
    assert_eq!(
        sends.len(),
        1,
        "only the paste can precede replacement: {sends:?}"
    );
    assert!(
        sends[0]["text"]
            .as_str()
            .unwrap()
            .starts_with("\u{1b}[200~")
    );
    assert_eq!(reads_after_first_key(rig), 0);
    assert_eq!(alerts(nonce), 1);
    no_replay(&attempted);
}

#[test]
fn owner_herdr_enter_reply_lost_never_replays_after_restart() {
    let attempted = attempt_case(
        8_114_704,
        false,
        None,
        busy_screen(),
        FaultCase::EnterReplyLost,
    );
    let (rig, completion, snapshot, nonce) = &attempted.first;
    assert_eq!(
        completion,
        &Completion::WriteUncertain("enter_failed".into()),
        "{snapshot}"
    );
    let sends = rig.sends();
    assert_eq!(
        sends.len(),
        2,
        "one paste and one unacknowledged Enter: {sends:?}"
    );
    assert_eq!(sends[1]["keys"], json!(["enter"]));
    assert_eq!(reads_after_first_key(rig), 0);
    assert_eq!(alerts(nonce), 1);
    no_replay(&attempted);
}
