use super::*;
use uuid::Uuid;

#[tokio::test(start_paused = true)]
async fn lane_permission_refresh_cannot_extend_or_auto_accept_a_plan() {
    let mut header = Header::new(808_123, Uuid::new_v4(), "fixture".into());
    header.lane_review = Some(true);
    let key = TurnKey::autonomous(808_123.try_into().unwrap(), header.execution_nonce, 1);
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    assert!(begin_display(
        (Path::new(""), &header, key),
        (&gate, epoch),
        None
    ));
    for (ai, id) in [
        (Dialect::Claude, "exit-plan-bypass"),
        (Dialect::Codex, "implement_plan"),
    ] {
        let ask = json!({"options":[{"kind":"allow_once","optionId":id}],
            "toolCall":{"toolCallId":"call","kind":"switch_mode"}});
        let answer = || TurnDisplay::form((&header, epoch), 1, &ask, true, true, ai);
        assert!(matches!(answer(), Some(None)));
        let shown = recorded_state(808_123).unwrap();
        shown.permission_shown();
        tokio::time::advance(Duration::from_secs(89)).await;
        shown.permission_shown();
        tokio::time::advance(Duration::from_secs(2)).await;
        assert!(shown.pick("allow".into(), || {}).is_none());
        assert!(answer().is_none());
        assert!(matches!(answer(), Some(None)));
        assert!(
            recorded_state(808_123)
                .unwrap()
                .pick("allow".into(), || {})
                .is_some()
        );
        assert!(answer().is_none());
    }
}
