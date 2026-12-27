use super::*;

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
