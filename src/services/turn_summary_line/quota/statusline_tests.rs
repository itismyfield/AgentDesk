use super::super::buckets;
use super::*;
use crate::services::turn_summary_line::quota::tests::{accounts, now};
use crate::services::turn_summary_line::{Footer, Outcome, render};
use proptest::prelude::*;
use proptest::test_runner::{RngSeed, TestRunner};
use serde_json::json;

fn record(root: &Path, session: &str, value: &Value, at: DateTime<Utc>) {
    let path = record_path(root, session);
    std::fs::write(&path, value.to_string()).unwrap();
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(at.into()))
        .unwrap();
}

fn value(session: &str) -> Value {
    json!({"session_id": session, "rate_limits": {
        "five_hour": {"used_percentage": 23.6, "resets_at": now().timestamp() + 9000},
        "seven_day": {"used_percentage": 61, "resets_at": 1793084400_i64}
    }})
}

fn session_quota(root: &Path, session: Option<&str>, at: DateTime<Utc>) -> Option<Quota> {
    read(root, session?, at)?.quota(at)
}

fn fallback(root: &Path, session: Option<&str>, at: DateTime<Utc>) -> Option<Quota> {
    let mut response = accounts();
    response.fetched_at = at;
    response.accounts[1].usage_fetched_at = Some(at.to_rfc3339());
    super::super::merge_claude(
        session_quota(root, session, at),
        super::super::claude(&response, at),
    )
}

#[test]
fn stdin_epoch_limits_render_percentages_and_kst_resets() {
    let root = tempfile::tempdir().unwrap();
    record(root.path(), "session-a", &value("session-a"), now());
    assert_eq!(
        render(
            Outcome::Completed,
            Footer {
                elapsed_ms: Some(1000),
                ended: Some(now()),
                quota: fallback(root.path(), Some("session-a"), now()),
                ..Footer::default()
            },
        ),
        "-# ⏱️ 1초 (09:00)\n-# 5h 24% (2h 30m, 11:30) · 7d 61% (4d 7h, 10/27 16:00)"
    );
}

#[test]
fn mismatched_session_is_rejected_before_cswap_fallback() {
    let root = tempfile::tempdir().unwrap();
    record(root.path(), "session-a", &value("session-b"), now());
    assert_eq!(
        fallback(root.path(), Some("session-a"), now())
            .unwrap()
            .five_hour
            .unwrap()
            .percent,
        15,
        "foreign session must use cswap, never its 24 percent"
    );
    assert_eq!(session_quota(root.path(), Some("session-a"), now()), None);
}

#[test]
fn fifteen_minutes_is_inclusive_and_stale_records_use_cswap() {
    let root = tempfile::tempdir().unwrap();
    record(root.path(), "session-a", &value("session-a"), now());
    let boundary = now() + chrono::Duration::seconds(900);
    assert_eq!(
        fallback(root.path(), Some("session-a"), boundary)
            .unwrap()
            .five_hour
            .unwrap()
            .percent,
        24
    );
    assert_eq!(
        fallback(
            root.path(),
            Some("session-a"),
            boundary + chrono::Duration::milliseconds(1)
        )
        .unwrap()
        .five_hour
        .unwrap()
        .percent,
        15,
        "expired record must use cswap's 15 percent"
    );
    assert_eq!(
        session_quota(
            root.path(),
            Some("session-a"),
            now() - chrono::Duration::milliseconds(1)
        ),
        None
    );
}

#[test]
fn missing_legacy_malformed_and_empty_records_preserve_cswap_or_omit_quota() {
    let root = tempfile::tempdir().unwrap();
    for session in [None, Some(""), Some("not-recorded")] {
        assert_eq!(
            fallback(root.path(), session, now())
                .unwrap()
                .five_hour
                .unwrap()
                .percent,
            15
        );
        assert_eq!(session_quota(root.path(), session, now()), None);
    }
    for malformed in [
        json!({}),
        json!({"session_id":"session-a"}),
        json!({"session_id":"session-a","rate_limits":null}),
        json!({"session_id":"session-a","rate_limits":{"five_hour":{
            "used_percentage":101,"resets_at":now().timestamp()+9000}}}),
    ] {
        record(root.path(), "session-a", &malformed, now());
        assert_eq!(
            session_quota(root.path(), Some("session-a"), now()),
            None,
            "{malformed}"
        );
        assert_eq!(
            fallback(root.path(), Some("session-a"), now())
                .unwrap()
                .five_hour
                .unwrap()
                .percent,
            15
        );
    }
    std::fs::write(record_path(root.path(), "session-a"), b"{incomplete").unwrap();
    assert_eq!(
        session_quota(root.path(), Some("session-a"), Utc::now()),
        None
    );
}

#[test]
fn zero_is_real_only_with_a_valid_future_window_and_one_window_can_survive() {
    let root = tempfile::tempdir().unwrap();
    let mut data = value("session-a");
    data["rate_limits"]["five_hour"]["used_percentage"] = json!(0);
    data["rate_limits"]["seven_day"]["resets_at"] = json!(now().timestamp());
    record(root.path(), "session-a", &data, now());
    let quota = session_quota(root.path(), Some("session-a"), now()).unwrap();
    assert_eq!(quota.five_hour.unwrap().percent, 0);
    assert_eq!(quota.seven_day, None);
    data["rate_limits"]["five_hour"]
        .as_object_mut()
        .unwrap()
        .remove("used_percentage");
    record(root.path(), "session-a", &data, now());
    assert_eq!(session_quota(root.path(), Some("session-a"), now()), None);
}

#[test]
fn model_effort_and_fast_are_read_without_quota() {
    let root = tempfile::tempdir().unwrap();
    let mut value = json!({
        "session_id": "session-a",
        "model": {"display_name": " Opus 5.5 ", "id": "claude-opus-5-5"},
        "effort": {"level": "ultracode"},
        "fast_mode": true
    });
    record(root.path(), "session-a", &value, now());
    let snapshot = read(root.path(), "session-a", now()).unwrap();
    assert_eq!(snapshot.model(), Some("Opus 5.5"));
    assert_eq!(snapshot.effort(), Some("ultra"));
    assert!(snapshot.fast());
    assert_eq!(snapshot.quota(now()), None);

    value["model"]["display_name"] = json!("Opus\nfooter");
    value["effort"]["level"] = json!(" ");
    value["fast_mode"] = json!(null);
    record(root.path(), "session-a", &value, now());
    let snapshot = read(root.path(), "session-a", now()).unwrap();
    assert_eq!(snapshot.model(), Some("claude-opus-5-5"));
    assert_eq!(snapshot.effort(), None);
    assert!(!snapshot.fast());
}

fn five_hour(reset: Value, used: u16, now: DateTime<Utc>) -> Option<(u8, i64)> {
    let data = json!({"buckets":[{"name":"5h","limit":100,"used":used,"reset":reset}]});
    let window = buckets(&data.to_string(), now, false)?.five_hour?;
    Some((window.percent, window.reset.timestamp()))
}

#[test]
fn codex_quota_epoch_windows_are_monotonic_and_reject_non_epochs() {
    const EPOCH: i64 = 1_800_000_000;
    let now = DateTime::<Utc>::from_timestamp(EPOCH, 0).unwrap();
    let cases = (
        0u16..=100,
        1i64..=604_800,
        1i64..=604_800,
        prop_oneof![
            any::<i64>(),
            Just(i64::MIN),
            Just(i64::MAX),
            (EPOCH - 1024)..=(EPOCH + 1024),
        ],
        proptest::collection::vec(any::<char>(), 0..=32),
    );
    TestRunner::new(ProptestConfig {
        cases: 128,
        rng_seed: RngSeed::Fixed(8803),
        failure_persistence: None,
        max_shrink_iters: 128,
        ..Default::default()
    })
    .run(&cases, |(used, left, step, arbitrary_epoch, characters)| {
        let earlier = EPOCH + left;
        let later = earlier + step;
        let percent = u8::try_from(used).unwrap();
        prop_assert_eq!(
            five_hour(json!(earlier), used, now),
            Some((percent, earlier))
        );
        prop_assert_eq!(five_hour(json!(later), used, now), Some((percent, later)));

        let expiry = DateTime::<Utc>::from_timestamp(earlier, 0).unwrap();
        prop_assert_eq!(five_hour(json!(earlier), used, expiry), None);
        prop_assert_eq!(
            five_hour(json!(later), used, expiry),
            Some((percent, later))
        );
        prop_assert_eq!(five_hour(json!(later), used + 101, now), None);

        let in_range =
            (EPOCH + 1..=DateTime::<Utc>::MAX_UTC.timestamp()).contains(&arbitrary_epoch);
        prop_assert_eq!(
            five_hour(json!(arbitrary_epoch), used, now),
            in_range.then_some((percent, arbitrary_epoch)),
        );
        for malformed in [
            json!(characters.into_iter().collect::<String>()),
            json!(later.to_string()),
            json!(later as f64 + 0.5),
            json!({"epoch": later}),
            Value::Null,
        ] {
            prop_assert_eq!(five_hour(malformed, used, now), None);
        }
        Ok(())
    })
    .unwrap_or_else(|error| panic!("seed=8803 {error}"));
}
