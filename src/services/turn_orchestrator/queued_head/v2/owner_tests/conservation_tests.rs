use super::*;
use crate::config::TestRuntimeRootGuard;

#[cfg(unix)]
#[test]
fn directory_sync_failure_issues_no_permit_and_recovery_requires_sync() {
    use crate::services::discord::runtime_store::durable_probe::{Plan, Step, Watch};
    let _root = TestRuntimeRootGuard::new();
    let mut owner = owner(727280);
    owner.enqueue(&item(100)).unwrap();
    let key = owner.reserve(attempt(100, "sync-pane"), payload()).unwrap();
    let watch = Watch::new(
        &path(727280),
        Plan {
            fail: vec![Step::ParentSync],
            ..Default::default()
        },
    );
    let result = owner.arm(&key, 1000);
    assert_eq!(
        usize::from(result.is_ok()),
        0,
        "actual directory sync failure must issue zero permits"
    );
    assert!(
        owner.recover().is_err(),
        "persistent parent sync failure cannot be adopted"
    );
    assert!(
        watch
            .events()
            .iter()
            .any(|event| event.step == Step::ParentSync && !event.ok)
    );
    drop(watch);
    owner.recover().unwrap();
    assert_eq!(
        owner.snapshot.head_injection.as_ref().unwrap().phase,
        HeadPhase::MayHaveSent
    );
    assert!(
        owner.arm(&key, 1001).is_err(),
        "recovery never recreates the lost permit"
    );
}
