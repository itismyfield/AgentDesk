use super::o_seed_observation::{Guard, key_totals, raw_process_totals, record_event};
use super::{load_inflight_state, load_inflight_state_read_only_result};
use crate::services::provider::ProviderKind;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn o_seed_observation_raw_totals_include_unguarded_and_other_keys() {
    let channel = 63_251_191;
    let before = raw_process_totals();
    let _ = load_inflight_state_read_only_result(&ProviderKind::Antigravity, channel);
    assert_eq!(
        key_totals(&ProviderKind::Antigravity, channel).readonly_inflight_load_calls,
        1
    );
    assert!(
        raw_process_totals().readonly_inflight_load_calls > before.readonly_inflight_load_calls
    );
    let guard = Guard::new(&ProviderKind::Claude, channel);
    tokio::spawn(async move {
        let _ = load_inflight_state(&ProviderKind::Antigravity, channel);
        let _ = load_inflight_state_read_only_result(&ProviderKind::Antigravity, channel);
        record_event(&ProviderKind::Antigravity, channel, "final_joined");
    })
    .await
    .unwrap();
    let raw = guard.raw_process_snapshot();
    assert!(raw.writable_inflight_load_calls >= 1);
    assert!(raw.readonly_inflight_load_calls >= 1);
    assert!(raw.event_count("final_joined") >= 1);
    let keyed = guard.snapshot();
    assert_eq!(keyed.writable_inflight_load_calls, 0);
    assert_eq!(keyed.readonly_inflight_load_calls, 0);
    assert_eq!(keyed.event_count("final_joined"), 0);
    assert_eq!(
        key_totals(&ProviderKind::Antigravity, channel).writable_inflight_load_calls,
        1
    );
    assert_eq!(
        key_totals(&ProviderKind::Antigravity, channel).readonly_inflight_load_calls,
        2
    );
}
