use serde_json::json;

use super::judge_tests::eligible;
use super::probe::{Counts, probe};

fn snapshot(channels: Vec<serde_json::Value>) -> String {
    json!({"schema": 1, "sample_id": "s1", "boot_epoch": "b1", "channels": channels}).to_string()
}

#[test]
fn a_wrapper_without_its_read_cursor_is_never_counted_adoptable() {
    let mut unread = eligible(1);
    unread["sources"][0]["wrapper"]["cursor"] = serde_json::Value::Null;
    let report = probe(&snapshot(vec![unread])).unwrap();
    assert_eq!(
        (report.counts.n, report.counts.k, report.counts.u),
        (1, 0, 1)
    );
    assert_eq!(report.reasons.get("wrapper.cursor"), Some(&1));
}
