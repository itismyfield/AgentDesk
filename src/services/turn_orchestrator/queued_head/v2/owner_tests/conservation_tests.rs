use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::services::turn_orchestrator::queued_head::v2::source_admission::AdmitError;
use proptest::prelude::*;
use proptest::test_runner::{RngSeed, TestCaseResult, TestRunner};
use std::collections::BTreeSet;

#[derive(Clone, Debug)]
enum Admission {
    Submit(u64),
    Retry,
    Reopen,
}

fn check_admissions(first: u64, steps: Vec<Admission>) -> TestCaseResult {
    use Admission::*;

    let _root = TestRuntimeRootGuard::new();
    let mut queue = owner(727281);
    let mut order = Vec::new();
    let mut sources = BTreeSet::new();
    let mut last = first;
    for step in [Submit(first)].into_iter().chain(steps).chain([Reopen]) {
        if let Reopen = step {
            drop(queue);
            queue = owner(727281);
        } else {
            if let Submit(id) = step {
                last = id;
            }
            let ids = [last, last + 10000];
            let expected = if ids.iter().any(|id| sources.contains(id)) {
                Ok(false)
            } else if order.len() == 30 {
                Err(AdmitError::Full)
            } else {
                sources.extend(ids);
                order.push(last);
                Ok(true)
            };
            prop_assert_eq!(queue.enqueue(&item(last)), expected, "enqueue({})", last);
        }
        let pending = &queue.snapshot.items;
        let actual = pending
            .iter()
            .map(|input| input.message_id)
            .collect::<Vec<_>>();
        prop_assert_eq!(&actual, &order);
        let stored = pending.iter().flat_map(|input| &input.source_message_ids);
        prop_assert_eq!(stored.clone().count(), sources.len());
        prop_assert_eq!(&stored.copied().collect::<BTreeSet<_>>(), &sources);
    }
    Ok(())
}

#[test]
fn queued_head_admission_order_survives_duplicate_and_reopen() {
    use Admission::*;

    let step = prop_oneof![
        2 => Just(Retry),
        2 => Just(Reopen),
        5 => (1u64..=32).prop_map(Submit),
        1 => (10001u64..=10032).prop_map(Submit),
    ];
    let cases = (1u64..=32, proptest::collection::vec(step, 1..=32));
    TestRunner::new(ProptestConfig {
        cases: 32,
        rng_seed: RngSeed::Fixed(8803),
        failure_persistence: None,
        ..Default::default()
    })
    .run(&cases, |(first, steps)| check_admissions(first, steps))
    .unwrap_or_else(|error| panic!("seed=8803 {error}"));

    check_admissions(1, vec![Retry]).unwrap();
    let full = (2..=30).map(Submit).chain([Reopen, Retry, Submit(31)]);
    check_admissions(1, full.collect()).unwrap();
}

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
