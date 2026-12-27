use super::*;

#[test]
fn held_and_partial_hosted_clear_reports_keep_input_discard_and_execution_separate() {
    for execution in [
        ExecutionCleanup::Held("provider remains alive".into()),
        ExecutionCleanup::Pending("hold fsync failed".into()),
    ] {
        let report = ClearReport {
            execution: Some(execution),
            conversation_reset: true,
            transition_busy: true,
            discarded: Some([MessageId::new(7_186_401)].into()),
            ..Default::default()
        };
        let reply = report.reply();
        assert!(
            reply.starts_with("대화는 초기화했어요.\n대기 메시지 1건을 비웠어요.\n"),
            "{reply}"
        );
        assert!(!reply.contains(SESSION_CLEARED_RESPONSE), "{reply}");
        assert!(reply.contains("/clear"), "{reply}");
        assert!(reply.contains("이전 실행"), "{reply}");
        assert!(!reply.contains("provider remains alive"), "{reply}");
        assert!(!reply.contains("hold fsync failed"), "{reply}");
    }
    let partial = ClearReport {
        execution: Some(ExecutionCleanup::Retired),
        discarded: None,
        failed: vec!["legacy_pending_discard"],
        ..Default::default()
    };
    let reply = partial.reply();
    assert!(reply.starts_with(COUNT_UNKNOWN), "{reply}");
    assert!(
        !reply.contains("0건") && !reply.contains(SESSION_CLEARED_RESPONSE),
        "{reply}"
    );
    assert!(
        !reply.contains("재시도"),
        "an unattempted discard must not claim a retry: {reply}"
    );
    assert!(
        reply.contains("이전 실행을 정리했어요.")
            && reply.contains("일부 정리를 완료하지 못했어요."),
        "{reply}"
    );
    let legacy = ClearReport {
        transition_busy: true,
        failed: vec!["legacy_pending_discard"],
        ..Default::default()
    };
    assert_eq!(
        legacy.warning(),
        Some(format!("⚠️ {RETRY_FAILED} {TRANSITION_BUSY}"))
    );
    let complete = ClearReport {
        execution: Some(ExecutionCleanup::Retired),
        discarded: Some(BTreeSet::new()),
        ..Default::default()
    };
    assert_eq!(complete.reply(), SESSION_CLEARED_RESPONSE);
}

#[test]
fn unclear_queue_discard_never_reports_a_clear_success() {
    for (failed, count_unknown) in [
        (Some("queue_publish"), true),
        (Some("queue_publish"), false),
        (Some("marker_unlink"), false),
        (None, true),
    ] {
        for execution in [
            None,
            Some(ExecutionCleanup::Retired),
            Some(ExecutionCleanup::Held("cleanup not confirmed".into())),
        ] {
            let mut cleared = ClearChannelResult::default();
            cleared.discarded_message_ids.push(MessageId::new(42));
            cleared.persistence.count_unknown = count_unknown;
            cleared.persistence.failed.extend(failed);
            let mut report = ClearReport {
                execution,
                conversation_reset: true,
                ..Default::default()
            };
            report.absorb(&cleared);
            let reply = report.reply();
            assert!(!report.confirmed(), "{report:?}");
            assert_eq!(report.discarded_count(), None);
            assert!(reply.starts_with(COUNT_UNKNOWN), "{reply}");
            assert!(!reply.contains("비웠어요."), "{reply}");
            assert!(!reply.contains(SESSION_CLEARED_RESPONSE), "{reply}");
            assert!(!reply.contains("대화는 초기화했어요."), "{reply}");
        }
    }
}

#[test]
fn an_unrelated_write_warning_keeps_the_verified_queue_count() {
    let mut cleared = ClearChannelResult::default();
    cleared.discarded_message_ids.push(MessageId::new(42));
    let mut report = ClearReport {
        failed: vec!["pg_boundary"],
        ..Default::default()
    };
    report.absorb(&cleared);
    assert_eq!(report.discarded_count(), Some(1));
    assert!(!report.confirmed());
    assert!(report.reply().contains("대기 메시지 1건을 비웠어요."));
}

#[test]
fn failed_clear_reports_the_running_turn_and_retry() {
    let report = ClearReport {
        native_completion: Some(false),
        failed: vec!["native_clear"],
        turn_continues: true,
        ..Default::default()
    };
    let reply = report.reply();
    let reason = report.warning().unwrap();
    assert!(reason.contains("/clear"));
    assert!(!reason.contains("복원될 수 있어요"));
    assert!(reply.contains("현재 턴이 계속 실행 중"));
    assert!(reply.contains("/clear"));
    assert!(!reply.contains(SESSION_CLEARED_RESPONSE));
}
