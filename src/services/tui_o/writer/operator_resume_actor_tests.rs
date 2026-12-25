use super::*;

fn seed_approval(harness: &Harness, provider: ShadowProvider) {
    let mut channel = harness.channel();
    let mut key = unit("ledger-only");
    key.channel_id = harness.channel_id;
    key.provider = provider;
    channel
        .append_ledger(LedgerEntry::Prepared {
            tool_card_members: Vec::new(),
            reply_to: None,
            notice_origin: None,
            nonce: None,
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
    }
}

#[tokio::test(start_paused = true)]
async fn operator_resume_projection_does_not_overtake_a_real_schema_blocked_record() {
    let (harness, path, _) = switched_over(b"");
    seed_approval(&harness, ShadowProvider::Claude);
    let line = serde_json::json!({"type":"assistant","uuid":"ambiguous","apiBlockIndex":0,
        "message":{"id":"ambiguous","content":[{"type":"text","text":"a"},{"type":"image"}]}});
    append(&path, format!("{line}\n").as_bytes());
    let mut channel = harness.channel();
    let source = channel.cursors().next().unwrap().source.clone();
    let mut capture = SourceCapture::open(source, 0).unwrap();
    let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
        panic!("capture failed")
    };
    channel
        .append_spool(&batch, &capture.prefix_hash())
        .unwrap();
    drop(channel);
    harness.gate.acquired();
    let (_stop, task) = spawn(harness.writer());
    let cause = task.await.unwrap().unwrap();
    assert!(matches!(cause.alarm, WriterAlarm::SchemaBlocked { .. }));
    assert!(harness.port.posts().is_empty());
    assert_eq!(
        harness
            .channel()
            .ledger()
            .approval(0)
            .unwrap()
            .consumed_serial,
        None
    );
}

#[tokio::test(start_paused = true)]
async fn an_approved_post_that_never_left_is_sent_after_restarts_and_posts_once() {
    let (harness, _path, _) = switched_over(b"");
    seed_approval(&harness, ShadowProvider::Claude);
    harness.gate.acquired();
    (harness.port.replies.lock().unwrap()).extend([Reply::NotSent, Reply::NotSent]);
    for _ in 0..4 {
        let (stop, task) = spawn(harness.writer());
        polls(3).await;
        halt(stop, task).await;
        age_ledger_past_resend_wait(&harness);
    }
    assert_eq!(harness.port.posts(), ["ledger-only payload"; 3]);
    assert_eq!(harness.port.history.lock().unwrap().len(), 1);
}
