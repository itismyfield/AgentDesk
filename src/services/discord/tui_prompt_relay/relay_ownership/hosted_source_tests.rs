use super::*;
use crate::services::discord::tui_direct_pending_start::{
    self as pending, PendingStartState, TuiDirectPendingStart,
};
use crate::services::tui_prompt_dedupe::hosted_source::{
    self,
    tests::{CHANNEL, Fixture, LOGICAL, N1, N2},
};

#[test]
fn an_output_source_survives_lease_and_pending_restore_without_restamping() {
    let fx = Fixture::new();
    let source = fx.source(N1, "native-one");
    fx.source(N2, "native-two");
    let shared = crate::services::discord::make_shared_data_for_tests();
    let lease = record_external_turn_lease_for_output(
        &shared,
        &ProviderKind::Claude,
        ChannelId::new(CHANNEL),
        LOGICAL,
        RuntimeHandoffKind::ClaudeTui,
        &source.path,
        chrono::Utc::now(),
    );
    assert_eq!(lease.hosted_source.as_ref().unwrap().execution_nonce, N1);
    assert_eq!(lease.hosted_source.as_ref().unwrap().source, source);
    let record = TuiDirectPendingStart {
        provider: "claude".into(),
        channel_id: CHANNEL,
        tmux_session_name: LOGICAL.into(),
        prompt_text: "original input".into(),
        anchor_message_id: CHANNEL + 1,
        lease_relay_owner: lease.relay_owner.as_str().into(),
        lease_runtime_kind: lease.runtime_kind.map(|kind| kind.as_str().to_owned()),
        lease_turn_id: lease.turn_id,
        lease_session_key: lease.session_key,
        generation: shared.restart.current_generation,
        created_at_ms: 0,
        observed_at_ms: 0,
        state: PendingStartState::Waiting,
        attempt_count: 0,
        captured_source: Some((source.path.display().to_string(), 0)),
        native_turn_id: None,
        hosted_source: lease.hosted_source,
        hosted_source_checked: false,
    };
    pending::persist(&record).unwrap();
    let restored = pending::load_all()
        .into_iter()
        .find(|saved| saved.anchor_message_id == record.anchor_message_id)
        .unwrap();
    assert_eq!(restored.hosted_source, record.hosted_source);
    assert_eq!(restored.hosted_source.as_ref().unwrap().execution_nonce, N1);
    let mut old_format = serde_json::to_value(&record).unwrap();
    old_format.as_object_mut().unwrap().remove("hosted_source");
    let old: TuiDirectPendingStart = serde_json::from_value(old_format).unwrap();
    assert!(old.hosted_source.is_none());
    assert_eq!(
        hosted_source::restore(
            "claude",
            LOGICAL,
            CHANNEL,
            old.captured_source.as_ref().unwrap(),
            ("native-one", N1),
        ),
        record.hosted_source,
        "the original native session and nonce restore N1 even while N2 is latest"
    );
    assert!(
        hosted_source::restore(
            "claude",
            LOGICAL,
            CHANNEL,
            old.captured_source.as_ref().unwrap(),
            ("native-one", "unrecorded-execution"),
        )
        .is_none()
    );
}
