use super::*;
use crate::services::tui_o::store::ledger::PieceDisposition;

fn seed_approval(harness: &Harness, provider: ShadowProvider) {
    let mut channel = harness.channel();
    let mut key = unit("ledger-only");
    key.channel_id = harness.channel_id;
    key.provider = provider;
    channel
        .append_ledger(LedgerEntry::Prepared {
            reply_to: None,
            notice_origin: None,
            local_retry: None,
            serial: 0,
            unit_key: key,
            piece_index: 0,
            payload: "ledger-only payload".into(),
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
    harness
        .store
        .record_operator_resume(harness.channel_id, 0, "operator", "restored")
        .unwrap();
}

fn native(provider: ShadowProvider, id: &str, text: &str) -> Vec<u8> {
    match provider {
        ShadowProvider::Claude => row(id, text),
        ShadowProvider::Codex => {
            let line = |kind: &str, payload: serde_json::Value| {
                format!("{}\n", serde_json::json!({"type":kind,"payload":payload}))
            };
            [
                line(
                    "event_msg",
                    serde_json::json!({"type":"task_started","turn_id":id}),
                ),
                line(
                    "response_item",
                    serde_json::json!({"type":"message","role":"assistant","id":id,
                    "content":[{"type":"output_text","text":text}]}),
                ),
                line(
                    "event_msg",
                    serde_json::json!({"type":"task_complete","turn_id":id}),
                ),
            ]
            .concat()
            .into_bytes()
        }
        ShadowProvider::Antigravity => unreachable!("pane fixture"),
    }
}

#[tokio::test(start_paused = true)]
async fn operator_resume_empty_spool_is_owed_before_wait_observation_at_300_seconds() {
    use std::time::Duration;
    let (harness, _, _) = switched_over(b"");
    harness.gate.acquired();
    seed_approval(&harness, ShadowProvider::Claude);
    harness.lease.busy.store(true, Ordering::SeqCst);
    let (alarms, stop, task) = spawn_waiting(&harness, Utc::now());
    waiting_poll(&stop, Duration::ZERO).await;
    assert!(harness.port.posts().is_empty());
    assert_eq!(harness.channel().ledger().next_serial(), 1);
    waiting_poll(&stop, Duration::from_millis(300_000)).await;
    assert!(alarms.raised.lock().unwrap().is_empty());
    waiting_poll(&stop, Duration::from_millis(1)).await;
    assert!(matches!(
        alarms.raised.lock().unwrap().as_slice(),
        [WriterAlarm::WaitingTooLong {
            ready: 1,
            prepared: None,
            ..
        }]
    ));
    harness.lease.busy.store(false, Ordering::SeqCst);
    waiting_poll(&stop, Duration::ZERO).await;
    assert_eq!(harness.port.posts(), ["ledger-only payload"]);
    assert_eq!(alarms.cleared.load(Ordering::SeqCst), 1);
    halt(stop, task).await;
}
