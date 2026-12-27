use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::services::turn_orchestrator::queued_head::v2::source_admission::{
    AdmitError, Admitted, Custody, Ticket,
};
use proptest::prelude::*;
use proptest::test_runner::{RngSeed, TestCaseResult, TestRunner};
use std::collections::BTreeSet;

#[derive(Clone, Debug)]
enum Admission {
    Submit(u64),
    Overlap,
    Retry,
    Reopen,
}

fn check_admissions(first: u64, steps: Vec<Admission>) -> TestCaseResult {
    use Admission::*;

    let _root = TestRuntimeRootGuard::new();
    let mut queue = owner(727281);
    let mut order = Vec::new();
    let mut opaque = Vec::new();
    let mut sources = BTreeSet::new();
    let mut last = first;
    let mut ticket = 0;
    let mut receipts = BTreeSet::new();
    for step in [Submit(first)].into_iter().chain(steps).chain([Reopen]) {
        if let Reopen = step {
            drop(queue);
            queue = owner(727281);
        } else {
            if !matches!(step, Retry) {
                ticket += 1;
            }
            match step {
                Submit(id) => last = id,
                Overlap => {
                    last = if last > 10000 {
                        last - 10000
                    } else {
                        last + 10000
                    }
                }
                _ => {}
            }
            let original = item(last);
            let ids = [last, last + 10000];
            let expected = if receipts.contains(&ticket) {
                Ok(Admitted::Duplicate)
            } else if ids.iter().all(|id| sources.contains(id)) {
                Err(AdmitError::SourceAlreadyKnown)
            } else if ids.iter().any(|id| sources.contains(id)) {
                opaque.push(json!(original));
                Ok(Admitted::RetainedOpaque)
            } else if order.len() == 30 {
                Err(AdmitError::Full)
            } else {
                order.push((last, ids.to_vec()));
                Ok(Admitted::Queued)
            };
            if expected.is_ok() {
                receipts.insert(ticket);
                sources.extend(ids);
            }
            let name = Ticket::new(&format!("input-{ticket}")).unwrap();
            let result = Custody::with_ticket(&original, name).advance(&mut queue);
            prop_assert_eq!(result, expected, "input {} ticket {}", last, ticket);
        }
        let pending = &queue.snapshot.items;
        let actual = pending
            .iter()
            .map(|input| (input.message_id, input.source_message_ids.clone()))
            .collect::<Vec<_>>();
        prop_assert_eq!(&actual, &order);
        let retained = &queue.snapshot.retained_inputs;
        prop_assert_eq!(retained.len(), opaque.len());
        for (entry, original) in retained.iter().zip(&opaque) {
            prop_assert!(matches!(
                entry.disposition,
                Some(RetainedDisposition::OpaqueUnsent)
            ));
            prop_assert_eq!(&json!(entry.input.original), original);
        }
        let stored = pending
            .iter()
            .chain(retained.iter().map(|entry| &entry.input.original))
            .flat_map(|input| &input.source_message_ids);
        prop_assert_eq!(&stored.copied().collect::<BTreeSet<_>>(), &sources);
    }
    Ok(())
}

#[test]
fn queued_head_admission_order_survives_duplicate_and_reopen() {
    use Admission::*;

    let step = prop_oneof![
        2 => Just(Overlap),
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
    check_admissions(1, vec![Overlap, Reopen, Retry, Submit(10001)]).unwrap();
    let full = (2..=30)
        .map(Submit)
        .chain([Reopen, Retry, Submit(30), Submit(31)]);
    check_admissions(1, full.collect()).unwrap();
}

#[test]
fn queued_head_same_ticket_after_reopen_is_duplicate() {
    use Admission::*;

    check_admissions(1, vec![Reopen, Retry]).unwrap();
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

#[cfg(unix)]
const PERSON_ORIGIN_TRACE: &str = r#"[
  {"step":"Init","binds":["machine","first","second"],"ownTurns":0,"queue":["machine","first","second"],"delivered":[]},
  {"step":"Promote","binds":["first","machine","second"],"ownTurns":0,"queue":["first","machine","second"],"delivered":[]},
  {"step":"Join","binds":["machine","second"],"ownTurns":0,"queue":["machine","second"],"delivered":["first"]},
  {"step":"Promote","binds":["second","machine"],"ownTurns":0,"queue":["second","machine"],"delivered":["first"]},
  {"step":"Join","binds":["machine"],"ownTurns":0,"queue":["machine"],"delivered":["first","second"]},
  {"step":"Idle","binds":[],"ownTurns":1,"queue":[],"delivered":["first","second"]}
]"#;

#[cfg(unix)]
#[test]
fn person_origin_queue_replays_the_tlc_path() {
    let _root = TestRuntimeRootGuard::new();
    let mut queue = owner(727282);
    let names = ["machine", "first", "second"];
    let trace: Vec<Value> = serde_json::from_str(PERSON_ORIGIN_TRACE).unwrap();
    let mut delivered = Vec::new();
    let mut own_turns = 0;
    for row in &trace {
        match row["step"].as_str().unwrap() {
            "Init" => {
                for (index, name) in names.iter().copied().enumerate() {
                    let original = item(index as u64 + 1);
                    let ticket = Ticket::new(name).unwrap();
                    let result = if name == "machine" {
                        queue.admit_with_context(
                            &original,
                            ticket,
                            json!({"origin":"headless","source":"http"}),
                        )
                    } else {
                        Custody::with_ticket(&original, ticket).advance(&mut queue)
                    };
                    assert_eq!(result, Ok(Admitted::Queued));
                }
            }
            "Promote" => {
                let front = queue.front().unwrap();
                assert!(queue.prefer_person(&front).unwrap());
            }
            "Join" | "Idle" => {
                let id = queue.front().unwrap().1.message_id;
                let name = names[id as usize - 1];
                let key = queue
                    .reserve(attempt(id, "person-origin-trace"), payload())
                    .unwrap();
                drop(queue.arm(&key, 100).unwrap());
                queue.settle(&key, true, 101).unwrap();
                assert!(
                    queue
                        .exact_turn(&Ticket::new(name).unwrap(), &item(id))
                        .unwrap()
                        .settled()
                );
                if name == "machine" {
                    own_turns += 1;
                } else {
                    delivered.push(name);
                }
            }
            other => panic!("unexpected TLC step {other}"),
        }
        let items = &queue.snapshot.items;
        let actual: Vec<_> = items
            .iter()
            .map(|i| names[i.message_id as usize - 1])
            .collect();
        let binds: Vec<_> = (0..items.len())
            .flat_map(|i| queue.snapshot.queued_binds(i))
            .map(|b| b.receipt.split(':').nth(1).unwrap())
            .collect();
        assert_eq!(
            json!([actual, binds, delivered, own_turns]),
            json!([
                row["queue"],
                row["binds"],
                row["delivered"],
                row["ownTurns"]
            ]),
            "{row}"
        );
    }
    assert_eq!(trace.len(), 6);
    assert_eq!(delivered, ["first", "second"]);
    assert!(queue.front().is_none());
    assert_eq!(own_turns, 1);
}

#[test]
fn partial_source_overlap_keeps_captionless_upload_and_exact_original() {
    let _root = TestRuntimeRootGuard::new();
    let mut queue = owner(727282);
    let text: PendingQueueItem = serde_json::from_value(json!({"author_id":7,"message_id":4101,"channel_id":727282,"source_message_ids":[4101],"queued_generation":5,"text":"already queued text"})).unwrap();
    let image: PendingQueueItem = serde_json::from_value(json!({"author_id":7,"message_id":4102,"channel_id":727282,"source_message_ids":[4101,4102],"queued_generation":6,"text":"already queued text\n","pending_uploads":["attachment://captionless-image.png"]})).unwrap();
    assert_eq!(
        Custody::with_ticket(&text, Ticket::new("text").unwrap()).advance(&mut queue),
        Ok(Admitted::Queued)
    );
    assert_eq!(
        Custody::with_ticket(&image, Ticket::new("image").unwrap()).advance(&mut queue),
        Ok(Admitted::RetainedOpaque)
    );
    drop(queue);
    let queue = owner(727282);
    assert_eq!(queue.snapshot.items.len(), 1);
    assert_eq!(queue.snapshot.items[0].message_id, 4101);
    assert_eq!(queue.snapshot.retained_inputs.len(), 1);
    assert_eq!(
        json!(queue.snapshot.retained_inputs[0].input.original),
        json!(image)
    );
    assert_eq!(
        queue.snapshot.retained_inputs[0]
            .input
            .original
            .pending_uploads,
        image.pending_uploads
    );
}
