use chrono::{DateTime, Utc};
use proptest::prelude::*;
use proptest::test_runner::{RngSeed, TestRunner};
use serde_json::{Value, json};

use super::buckets;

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
