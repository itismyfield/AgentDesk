use super::*;
use crate::services::claude::fresh_notice::posted_for_tests;

const CHANNEL: u64 = 9_000_000_008_521;
const LOGICAL: &str = "adk-i8521-resume-strikes";

fn session() -> String {
    uuid::Uuid::new_v4().to_string()
}

// Two never-started resumes of one session in a row send the third launch fresh, told once.
#[test]
fn two_never_started_resumes_in_a_row_start_the_next_launch_fresh_with_one_notice() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let lost = session();
    retired(LOGICAL, &lost).unwrap();
    assert!(resumable(None, CHANNEL, LOGICAL, &lost));
    retired(LOGICAL, &lost).unwrap();
    assert!(!resumable(None, CHANNEL, LOGICAL, &lost));
    assert!(!resumable(None, CHANNEL, LOGICAL, &lost));
    assert_eq!(posted_for_tests(&lost), 1);
}

// A resume that started between two never-started ones resets the count.
#[test]
fn a_started_resume_resets_the_count() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let kept = session();
    retired(LOGICAL, &kept).unwrap();
    started(LOGICAL, &kept);
    retired(LOGICAL, &kept).unwrap();
    assert!(resumable(None, CHANNEL, LOGICAL, &kept));
    assert_eq!(posted_for_tests(&kept), 0);
}

// Never-started resumes of different sessions never add up.
#[test]
fn never_started_resumes_of_other_sessions_do_not_add_up() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (first, second) = (session(), session());
    retired(LOGICAL, &first).unwrap();
    retired(LOGICAL, &second).unwrap();
    retired(LOGICAL, &first).unwrap();
    assert!(resumable(None, CHANNEL, LOGICAL, &first));
    assert!(resumable(None, CHANNEL, LOGICAL, &second));
    assert_eq!(posted_for_tests(&first) + posted_for_tests(&second), 0);
}
