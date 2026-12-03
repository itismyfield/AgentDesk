use super::super::*;
use crate::services::tui_o::store::ledger::{PieceDisposition, ResumeApproval};

fn approved() -> (Harness, ResumeApproval) {
    let harness = Harness::new();
    harness.gate.acquired();
    let mut channel = harness.channel();
    channel
        .append_ledger(LedgerEntry::Prepared {
            reply_to: None,
            notice_origin: None,
            local_retry: None,
            serial: 0,
            unit_key: unit("original"),
            piece_index: 0,
            payload: "original bytes".into(),
            anchor_id: 100,
            epoch: 1,
        })
        .unwrap();
    channel
        .append_ledger(LedgerEntry::Rejected {
            serial: 0,
            status: 403,
        })
        .unwrap();
    drop(channel);
    let approval = harness
        .store
        .record_operator_resume(CHANNEL, 0, "operator", "restored")
        .unwrap();
    (harness, approval)
}

#[tokio::test]
async fn operator_resume_unsent_append_errors_restore_approval_and_post_once() {
    use crate::services::tui_o::store::fault::{self, Keep, Step as At};
    for keep in [Keep::Nothing, Keep::Half, Keep::All] {
        let (harness, approval) = approved();
        let mut writer = harness.writer();
        let planted = fault::plant(
            &ledger_path(&harness),
            At::Append(keep),
            std::io::ErrorKind::StorageFull,
            Some(1),
        );
        assert_eq!(
            writer.deliver(&piece("original", "original bytes")).await,
            Step::Stopped
        );
        let cause = writer.stop_cause().cloned().unwrap();
        assert_eq!(cause.unsent.as_ref().unwrap().serial(), 1);
        assert!(harness.port.posts().is_empty());
        drop(planted);
        drop(writer);
        let era = harness.store.read_era().unwrap().unwrap();
        let channel = harness
            .store
            .open_channel_withdrawing(&era, CHANNEL, cause.unsent.as_ref())
            .unwrap()
            .unwrap();
        assert_eq!(channel.ledger().approval(0), Some(&approval));
        let mut writer = ChannelWriter::new(
            channel,
            harness.gate.clone(),
            harness.port.clone(),
            harness.lease.clone(),
            harness.alarms.clone(),
        );
        assert_eq!(
            writer.deliver(&piece("original", "original bytes")).await,
            Step::Done
        );
        assert_eq!(harness.port.posts(), ["original bytes"], "{keep:?}");
    }
}
