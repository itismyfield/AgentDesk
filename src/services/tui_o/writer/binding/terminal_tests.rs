use super::*;
const CHANNEL: u64 = 706_101;
#[test]
fn native_index_keeps_the_first_original_for_each_execution_and_first_resolution() {
    let source = SourceId {
        session_id: "original".into(),
        path: "source.jsonl".into(),
        dev: 7,
        ino: 9,
    };
    let unrelated = SourceId {
        ino: 99,
        ..source.clone()
    };
    let refreshed = SourceId {
        dev: 12,
        ..source.clone()
    };
    let event = |seq, channel_id, nonce: &str, record| BindingEvent {
        seq,
        channel_id,
        provider: ShadowProvider::Claude,
        tmux_session: "owner".into(),
        execution_nonce: nonce.into(),
        record,
        committed_at: Utc::now(),
    };
    let bound = |new, cause| BindingRecord::Bound {
        old: None,
        new,
        cause,
        parent_hint: None,
        evidence: BindingEvidence {
            hook_event: "user_prompt_submit".into(),
            received_at: Utc::now(),
            reclaims: false,
        },
    };
    let resolved = |source| BindingRecord::Resolved {
        resolves_seq: 1,
        source,
    };
    let rows = vec![
        event(
            1,
            CHANNEL,
            "first",
            bound(
                BindingTarget::Pending {
                    payload_session_id: "pending".into(),
                    payload_transcript_path: "source.jsonl".into(),
                },
                BindingCause::Startup,
            ),
        ),
        event(
            2,
            CHANNEL,
            "second",
            bound(BindingTarget::Source(source.clone()), BindingCause::Resume),
        ),
        event(3, CHANNEL + 1, "first", resolved(unrelated.clone())),
        event(4, CHANNEL, "first", resolved(source.clone())),
        event(
            5,
            CHANNEL,
            "second",
            bound(
                BindingTarget::Source(refreshed.clone()),
                BindingCause::SameSessionVerified,
            ),
        ),
    ];
    let index = NativeBindings::new(CHANNEL, rows, None);
    let target = |nonce| serde_json::json!({ "owner": "owner", "execution_nonce": nonce });
    assert_eq!(index.for_source(&source, None).unwrap().seq, 1);
    assert_eq!(
        index
            .for_source(&source, Some(&target("first")))
            .unwrap()
            .seq,
        1
    );
    assert_eq!(
        index
            .for_source(&source, Some(&target("second")))
            .unwrap()
            .seq,
        2
    );
    assert!(index.for_source(&source, Some(&target("other"))).is_none());
    assert!(index.for_source(&unrelated, None).is_none());
    assert_eq!(index.first_resolution(1), Some(&unrelated));
    assert_eq!(index.latest_bound().map(|event| event.seq), Some(5));
    assert_eq!(index.refreshed_after("owner", &source, 2), Some(&refreshed));
    assert_eq!(index.refreshed_after("owner", &source, 5), None);
}
