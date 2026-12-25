use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::services::discord::runtime_store::durable_publish::flush_probe::{Plan, Step, Watch};
use crate::services::tui_input::human_frame::idle;

fn read(history: &Registry) -> String {
    std::fs::read_to_string(&history.path).unwrap()
}

fn watch(history: &Registry, fail: Vec<Step>) -> Watch {
    Watch::new(history.path.parent().unwrap(), Plan { fail, block: None })
}

fn events(history: &Registry) -> Vec<Value> {
    history.json().unwrap()["passive"]
        .as_array()
        .unwrap()
        .iter()
        .chain(history.json().unwrap()["live"].as_array().unwrap())
        .flat_map(|p| {
            p.get("entry")
                .unwrap_or(p)
                .get("events")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .collect()
}

fn not_sent(input: &Value, phase: &str) -> Value {
    let mut input = input.clone();
    input["phase"] = json!(phase);
    json!({"input": input, "disposition": "known_not_sent"})
}

#[test]
fn s4_hist_an_identified_row_keeps_only_its_exact_owner() {
    let _root = TestRuntimeRootGuard::new();
    let (_dir, path, history) = setup();
    let frame = idle("ann", "7", "identified");
    let a = key(510, &path, false);
    let b = key(511, &path, false);
    history.prepare("history-test", &input(&a, &frame)).unwrap();
    let row = (&*path, 0, "codex", Some("row-A"), frame.as_str());
    assert_eq!(history.receipt("history-test", &a, row), Some(true));
    history.prepare("history-test", &input(&b, &frame)).unwrap();
    history
        .project(&projection(None, &[], &[a.clone(), b.clone()]))
        .unwrap();
    assert_eq!(history.receipt("history-test", &b, row), None);
    assert_eq!(history.receipt("history-test", &a, row), Some(true));
    assert_eq!(events(&history).len(), 1);
}

#[test]
fn history_v2_only_an_exact_not_sent_reserved_attempt_releases_its_candidate() {
    let _root = TestRuntimeRootGuard::new();
    let (_dir, path, history) = setup();
    let frame = idle("ann", "7", "abandon me");
    let a = key(520, &path, false);
    let b = key(521, &path, false);
    let ia = input(&a, &frame);
    history.prepare("history-test", &ia).unwrap();
    history.prepare("history-test", &input(&b, &frame)).unwrap();
    let row = (&*path, 0, "codex", Some("row-B"), frame.as_str());
    for unproven in [json!({"input": ia}), not_sent(&ia, "may_have_sent")] {
        let mut snapshot = projection(None, &[], std::slice::from_ref(&b));
        snapshot["retained_inputs"] = json!([unproven]);
        history.project(&snapshot).unwrap();
        assert_eq!(
            history.receipt("history-test", &b, row),
            None,
            "a retained attempt without the exact Reserved proof may still own the row"
        );
    }
    let mut snapshot = projection(None, &[], std::slice::from_ref(&b));
    snapshot["retained_inputs"] = json!([not_sent(&ia, "reserved")]);
    history.project(&snapshot).unwrap();
    assert_eq!(history.receipt("history-test", &b, row), Some(true));
    let passive = history.json().unwrap()["passive"].clone();
    assert!(
        passive
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["state"] == "abandoned" && p["registration"]["key"] == a)
    );

    let lone = idle("ann", "7", "never pasted");
    let c = key(522, &path, false);
    let ic = input(&c, &lone);
    history.prepare("history-test", &ic).unwrap();
    assert!(super::super::super::known(&lone));
    let mut snapshot = projection(None, &[], &[]);
    snapshot["retained_inputs"] = json!([not_sent(&ic, "reserved")]);
    history.project(&snapshot).unwrap();
    assert!(
        !super::super::super::known(&lone),
        "a frame proven never pasted marks no native row as injected"
    );
}

#[test]
fn history_v2_reopened_extended_key_releases_only_on_matching_not_sent_proof() {
    let _root = TestRuntimeRootGuard::new();
    let (_dir, path, history) = setup();
    let frame = idle("ann", "7", "shared row");
    let a = input(&key(523, &path, false), &frame);
    let b = key(524, &path, false);
    history.prepare("history-test", &a).unwrap();
    history.prepare("history-test", &input(&b, &frame)).unwrap();
    let mut disk = history.json().unwrap();
    disk["live"][0]["registration"]["key"]["future"] = json!(true);
    std::fs::write(&history.path, disk.to_string()).unwrap();
    let history = Registry::at(history.path.clone());
    let row = (&*path, 0, "codex", Some("shared"), frame.as_str());
    let mut snapshot = projection(None, &[], std::slice::from_ref(&b));
    let mut other = a.clone();
    other["attempt"]["target"]["future"] = json!(true);
    snapshot["retained_inputs"] = json!([not_sent(&other, "reserved")]);
    history.project(&snapshot).unwrap();
    assert_eq!(history.receipt("history-test", &b, row), None);
    snapshot["retained_inputs"] = json!([not_sent(&a, "reserved")]);
    history.project(&snapshot).unwrap();
    assert_eq!(history.receipt("history-test", &b, row), Some(true));
}

#[test]
fn history_v2_reopened_non_object_planned_attempt_allows_unrelated_receipt() {
    let _root = TestRuntimeRootGuard::new();
    let (_dir, path, history) = setup();
    let frame = idle("ann", "7", "same frame");
    let a = key(525, &path, true);
    let b = key(526, &path, false);
    history.prepare("history-test", &input(&a, &frame)).unwrap();
    history.prepare("history-test", &input(&b, &frame)).unwrap();
    let mut disk = history.json().unwrap();
    disk["planned"][0]["key"]["attempt"] = json!("future");
    std::fs::write(&history.path, disk.to_string()).unwrap();
    let history = Registry::at(history.path.clone());
    let row = (&*path, 0, "codex", Some("bound"), frame.as_str());
    assert_eq!(history.receipt("history-test", &b, row), Some(true));
}

#[test]
fn history_v2_unconfirmed_publication_recovers_or_refuses_a_third_state() {
    for third in [false, true] {
        let _root = TestRuntimeRootGuard::new();
        let (_dir, path, history) = setup();
        let a = key(540, &path, false);
        let b = key(541, &path, false);
        {
            let _failing = watch(&history, vec![Step::ParentSync]);
            assert!(history.prepare("history-test", &input(&a, "A")).is_err());
            let candidate = read(&history);
            assert!(
                history.prepare("history-test", &input(&b, "B")).is_err(),
                "an undurable candidate is never built on"
            );
            assert_eq!(read(&history), candidate);
        }
        if third {
            let other = "{\n  \"entries\": []\n}";
            std::fs::write(&history.path, other).unwrap();
            assert!(history.prepare("history-test", &input(&b, "B")).is_err());
            assert_eq!(read(&history), other, "third state preserved");
            continue;
        }
        let probe = watch(&history, vec![]);
        history.prepare("history-test", &input(&b, "B")).unwrap();
        assert!(!probe.flushed(Step::ParentSync).is_empty());
        assert_eq!(history.json().unwrap()["live"].as_array().unwrap().len(), 2);
    }
}

#[test]
fn history_v2_unconfirmed_candidate_that_never_landed_releases_pending_on_the_old_bytes() {
    let _root = TestRuntimeRootGuard::new();
    let (_dir, path, history) = setup();
    history
        .prepare("history-test", &input(&key(580, &path, false), "A"))
        .unwrap();
    let old = read(&history);
    // The old bytes still stand, as when an unconfirmed candidate never replaced them.
    let digest = |raw: &str| blake3::hash(raw.as_bytes());
    *history.pending.lock().unwrap() = Some((digest(&old), digest("{\"never\":\"landed\"}")));
    for (id, frame) in [(581, "B"), (582, "C")] {
        history
            .prepare("history-test", &input(&key(id, &path, false), frame))
            .expect("old bytes confirm the transition was not committed");
    }
    assert!(history.pending.lock().unwrap().is_none());
    assert_eq!(history.json().unwrap()["live"].as_array().unwrap().len(), 3);
}
