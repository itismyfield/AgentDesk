use serde_json::{Value, json};

use super::judge::{Judgment, Verdict, judge};
use super::{Evidence, Obligation};

/// A history channel every boundary check passes: a current source consumed to a quiet suffix with a
/// linked wrapper, one replaced and one exited past source, an empty named one, receipts complete.
pub(super) fn eligible(channel: u64) -> Value {
    let clear: serde_json::Map<String, Value> = Obligation::ALL
        .iter()
        .map(|kind| (super::judge::snake(kind), json!("clear")))
        .collect();
    let past = |retirement| {
        json!({"role": "retired", "bytes": 70_000, "proof": "linked", "prefix": "strict",
            "retirement": retirement, "receipts": "complete"})
    };
    json!({
        "channel": channel, "provider": "codex", "runtime_kind": "codex_tui", "role": "gateway",
        "store": "fresh", "candidate": "pending",
        "discovery": "complete", "recovery": "complete",
        "obligations": clear, "emission_epoch": 7, "anchor": {"status": "latest", "id": 900},
        "sources": [
            {"role": "current", "bytes": 4096, "proof": "linked", "native_cursor": 4000,
             "prefix": "strict", "suffix": "quiet", "closed": "own", "receipts": "complete",
             "wrapper": {"proof": "linked", "cursor": 900, "eof": 900, "floor": 900,
                         "suffix": "quiet", "backlog": "clear"}},
            past("replaced"),
            past("exited"),
            {"role": "named", "bytes": 0},
        ],
    })
}

pub(super) fn judged(evidence: &Value) -> Judgment {
    let evidence: Evidence = serde_json::from_value(evidence.clone()).unwrap();
    judge(&evidence)
}

fn with(pointer: &str, value: Value) -> Value {
    let mut evidence = eligible(1);
    match value {
        Value::Null => {
            let (parent, key) = pointer.rsplit_once('/').unwrap();
            let parent = evidence.pointer_mut(parent).unwrap();
            if let Some(object) = parent.as_object_mut() {
                object.remove(key);
            }
        }
        value => *evidence.pointer_mut(pointer).unwrap() = value,
    }
    evidence
}

#[test]
fn every_wrapper_spool_counts_against_the_file_budget() {
    let sized = |currents: usize| {
        let mut evidence = eligible(1);
        let current = evidence["sources"][0].clone();
        evidence["sources"] = Value::Array(vec![current; currents]);
        judged(&evidence)
    };
    assert_eq!(
        sized(32).boundary,
        Verdict::Eligible,
        "32 rollouts and 32 spools"
    );
    let over = sized(33);
    assert!(over.refused.contains("budget_sources"), "{over:?}");
}
