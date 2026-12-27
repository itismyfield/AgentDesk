use super::*;
use adk_runtime::services::tui_o::turn_mode::TestConfirmation;

#[tokio::test(start_paused = true)]
async fn failed_unknown_notice_retries_without_recording_success() {
    let channel = 6_218_703;
    let _confirmed = TestConfirmation::new(channel);
    let fake = Fake::new(&[channel], UNKNOWN);
    *lock(&fake.head) = Some(7);
    fake.notice_error.store(true, Ordering::SeqCst);
    let run = supervise(&fake);
    wait(61).await;
    assert_eq!(fake.notice_secs(), [60]);
    assert!(lock(&fake.notice_ok).is_empty());
    assert!(status(channel).unwrap()["unknown_notice"]["posted_at"].is_null());
    fake.notice_error.store(false, Ordering::SeqCst);
    wait(33).await;
    run.abort();
    assert_eq!(lock(&fake.notice_ok).len(), 1, "failed send must retry");
}
