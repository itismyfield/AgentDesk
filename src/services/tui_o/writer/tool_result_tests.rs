//! Tool output stays internal even when a command failed or an older writer owed a retry.

use super::*;
use crate::services::tui_o::store::ledger::LocalRetryMark;

fn record(value: serde_json::Value) -> CapturedRecord {
    let line = serde_json::to_vec(&value).unwrap();
    CapturedRecord {
        start: 0,
        end: line.len() as u64 + 1,
        line,
    }
}

fn result(id: &str, content: serde_json::Value, error: bool) -> CapturedRecord {
    record(serde_json::json!({"type":"user", "uuid":format!("u-{id}"),
        "message":{"content":[{"type":"tool_result", "tool_use_id":id,
        "is_error":error, "content":content}, {"type":"text", "text":"user followup"}]}}))
}

fn key(id: &str) -> UnitKey {
    UnitKey {
        kind: UnitKind::ToolResult,
        ..unit(id)
    }
}

#[tokio::test]
async fn tool_results_are_excluded_durably_for_strings_arrays_success_and_replay() {
    let cases = [
        (
            "trace",
            serde_json::json!("Exit code 1\nTraceback: private path"),
            true,
        ),
        (
            "array",
            serde_json::json!([{ "type":"text", "text":"private API response" },
            {"type":"image", "source":{"data":"private"}},
            {"type":"text", "text":"JSONDecodeError"}]),
            true,
        ),
        (
            "object",
            serde_json::json!({"error":{"secret":"private"}}),
            true,
        ),
        ("success", serde_json::json!("private success data"), false),
    ];
    let harness = Harness::new();
    harness.gate.acquired();
    for _ in 0..2 {
        let mut writer = harness.writer();
        let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
        for (id, content, error) in &cases {
            let row = result(id, content.clone(), *error);
            let items = deriver.derive(&row);
            assert!(
                matches!(items.as_slice(), [Derived::Excluded { unit_key, reason }]
                if unit_key == &key(id) && reason == "tool_result_internal"),
                "{id}: {items:?}"
            );
            assert!(deriver.knows(id, UnitKind::ToolResult));
            assert!(deriver.sealed(id, UnitKind::ToolResult));
            assert!(!deriver.has_unsealed());
            for item in items {
                assert_eq!(writer.deliver(&item).await, Step::Done);
            }
            assert!(deriver.derive(&row).is_empty(), "fork copy stays sealed");
            assert_eq!(
                writer.store().ledger().excluded(&key(id)),
                Some("tool_result_internal")
            );
        }
        assert_eq!(writer.store().ledger().next_serial(), 0);
        assert_eq!(writer.store().ledger().violation(), None);
    }
    assert!(harness.port.posts().is_empty());
}

#[tokio::test]
async fn interrupt_placeholder_then_real_tool_result_keeps_the_writer_running_across_replay() {
    let user = |text: &str| {
        record(serde_json::json!({"type":"user", "message":{"content":[
        {"type":"tool_result", "tool_use_id":"t", "is_error":true, "content":text}]}}))
    };
    let rows = [
        user("[Tool call interrupted: the session ended before this call's result was recorded]"),
        user("Exit code 137"),
    ];
    let harness = Harness::new();
    harness.gate.acquired();
    // A restart re-reads the same lines into a fresh deriver.
    for _ in 0..2 {
        let (mut writer, mut deriver) = (
            harness.writer(),
            UnitDeriver::new(CHANNEL, ShadowProvider::Claude),
        );
        for item in rows.iter().flat_map(|row| deriver.derive(row)) {
            assert_eq!(writer.deliver(&item).await, Step::Done, "{item:?}");
        }
        assert_eq!(
            writer.store().ledger().excluded(&key("t")),
            Some("tool_result_internal")
        );
    }
    assert_eq!(harness.alarms.taken(), []);
}

#[tokio::test]
async fn tool_result_suppression_preserves_assistant_text_and_provider_api_errors() {
    let harness = Harness::new();
    harness.gate.acquired();
    let mut writer = harness.writer();
    let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
    let rows = [
        result("failed", serde_json::json!("raw traceback"), true),
        record(
            serde_json::json!({"type":"assistant", "uuid":"body", "apiBlockIndex":0,
            "message":{"id":"body", "content":[{"type":"text", "text":"Exit code 1: I fixed the command."},
            {"type":"tool_use", "id":"tool", "name":"Bash", "input":{"command":"private"}},
            {"type":"text", "text":"The check now passes."}]}}),
        ),
        record(
            serde_json::json!({"type":"assistant", "uuid":"api-error", "isApiErrorMessage":true,
            "message":{"model":"<synthetic>", "content":[{"type":"text", "text":"API Error: 529 overloaded"}]}}),
        ),
    ];
    for row in rows {
        for item in deriver.derive(&row) {
            assert_eq!(writer.deliver(&item).await, Step::Done);
        }
    }
    assert_eq!(
        harness.port.posts(),
        [
            "Exit code 1: I fixed the command.",
            "The check now passes.",
            "API Error: 529 overloaded"
        ]
    );
    assert_eq!(harness.alarms.taken(), []);
}

#[test]
fn codex_tool_results_are_excluded_for_each_supported_output_shape() {
    let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
    for kind in [
        "function_call_output",
        "custom_tool_call_output",
        "tool_search_output",
    ] {
        let row = record(serde_json::json!({"type":"response_item", "payload":{
            "type":kind, "call_id":kind, "output":"Exit code 1: private data"}}));
        let items = deriver.derive(&row);
        assert!(
            matches!(items.as_slice(), [Derived::Excluded { unit_key, reason }]
            if unit_key.kind == UnitKind::ToolResult && reason == "tool_result_internal")
        );
    }
}

#[tokio::test(start_paused = true)]
async fn legacy_tool_result_retries_and_refusals_are_excluded_across_restart() {
    for case in [
        "budget", "prepared", "landed", "posted", "rejected", "approved",
    ] {
        let harness = Harness::new();
        harness.gate.acquired();
        harness.port.say(BOT + 1, "history is readable");
        let landed =
            (case == "landed").then(|| harness.port.say(BOT, "legacy private traceback").id);
        let mut store = harness.channel();
        store
            .append_ledger(LedgerEntry::Prepared {
                reply_to: None,
                notice_origin: None,
                serial: 0,
                unit_key: key("legacy"),
                piece_index: 0,
                payload: "legacy private traceback".into(),
                anchor_id: 100,
                epoch: 1,
                local_retry: Some(LocalRetryMark::Budget),
            })
            .unwrap();
        let outcome = match case {
            "budget" => Some(LedgerEntry::NotFound { serial: 0 }),
            "posted" => Some(LedgerEntry::Posted {
                serial: 0,
                msg_id: 999,
                confirmation: None,
            }),
            "rejected" | "approved" => Some(LedgerEntry::Rejected {
                serial: 0,
                status: 403,
            }),
            _ => None,
        };
        if let Some(outcome) = outcome {
            store.append_ledger(outcome).unwrap();
        }
        drop(store);
        if case == "approved" {
            harness
                .store
                .record_operator_resume(CHANNEL, 0, "operator", "restored")
                .unwrap();
        }
        let old = Derived::Piece(PieceWork {
            output_origin: None,
            unit_key: key("legacy"),
            index: 0,
            payload: "legacy private traceback".into(),
            notice_origin: None,
            reply: None,
        });
        for _ in 0..2 {
            let mut writer = harness.writer();
            assert!(!writer.is_stopped(), "{case}");
            assert_eq!(
                writer.store().ledger().excluded(&key("legacy")),
                Some("tool_result_internal"),
                "{case}: excluded at startup"
            );
            assert!(
                writer.store().ledger().resume_pieces().next().is_none(),
                "{case}: no operator resend"
            );
            assert_eq!(
                writer
                    .retry_local(Utc::now() + chrono::Duration::days(1))
                    .await,
                Step::Done,
                "{case}"
            );
            assert_eq!(writer.deliver(&old).await, Step::Done, "{case}");
            assert!(!writer.has_local_retry(), "{case}");
            assert_eq!(
                writer.store().ledger().excluded(&key("legacy")),
                Some("tool_result_internal"),
                "{case}"
            );
            assert_eq!(writer.store().ledger().violation(), None, "{case}");
            assert!(writer.store().ledger().unresolved().is_none(), "{case}");
            assert_eq!(writer.store().ledger().next_serial(), 1, "{case}");
        }
        let mut writer = harness.writer();
        assert_eq!(
            writer
                .deliver(&piece("following", "assistant following"))
                .await,
            Step::Done,
            "{case}"
        );
        assert_eq!(harness.port.posts(), ["assistant following"], "{case}");
        let original = writer.store().ledger().piece(0).unwrap();
        match case {
            "landed" => assert_eq!(
                original.outcome,
                Some(PieceOutcome::Posted(landed.unwrap()))
            ),
            "posted" => assert_eq!(original.outcome, Some(PieceOutcome::Posted(999))),
            "rejected" | "approved" => {
                assert_eq!(original.outcome, Some(PieceOutcome::Rejected(403)))
            }
            _ => assert_eq!(original.outcome, Some(PieceOutcome::NotFound)),
        }
        if case == "approved" {
            assert_eq!(
                writer.store().ledger().approval(0).unwrap().consumed_serial,
                None
            );
        }
    }
}

fn image_row(id: &str, images: &[(&str, &str)]) -> CapturedRecord {
    let content = images.iter().map(|(media_type, data)| {
        serde_json::json!({"type":"image", "source":{"type":"base64", "media_type":media_type, "data":data}})
    }).collect();
    result(id, serde_json::Value::Array(content), false)
}

const PNG: (&str, &str) = ("image/png", "iVBORw0KGgo=");
const JPEG: (&str, &str) = ("image/jpeg", "/9j/");

fn image_work(writer: &mut Writer, row: &CapturedRecord) -> Vec<Derived> {
    super::super::actor::fresh_resume::configured_deriver(
        writer.channel(),
        ShadowProvider::Claude,
        writer.store().ledger(),
    )
    .derive(row)
}

#[tokio::test(start_paused = true)]
async fn tool_image_post_restart_never_reposts_an_attempted_or_committed_image() {
    let harness = Harness::new();
    harness.gate.acquired();
    let mut writer = harness.writer();
    let old = image_row("before-activation", &[JPEG]);
    for item in UnitDeriver::new(CHANNEL, ShadowProvider::Claude).derive(&old) {
        assert_eq!(writer.deliver(&item).await, Step::Done);
    }
    drop(writer);

    let mut writer = harness.writer();
    for item in image_work(&mut writer, &old) {
        assert_eq!(writer.deliver(&item).await, Step::Done);
    }
    assert!(harness.port.posts().is_empty());

    let new = image_row("new-call", &[PNG]);
    let work = image_work(&mut writer, &new);
    let image = work
        .first()
        .expect("the row owes an image before its exclusion");
    harness.port.lazy.store(true, Ordering::SeqCst);
    let (_release, hold) = tokio::sync::oneshot::channel();
    *harness.port.hold.lock().unwrap() = Some(hold);
    {
        let sending = writer.deliver(image);
        let sending = std::pin::pin!(sending);
        assert!(futures::poll!(sending).is_pending());
        assert_eq!(harness.port.attachments.lock().unwrap().len(), 1);
        assert_eq!(harness.port.history.lock().unwrap().len(), 1);
    }
    assert!(writer.store().ledger().unresolved().is_some());
    assert!(writer.store().ledger().excluded(&key("new-call")).is_none());
    drop(writer);

    let mut writer = harness.writer();
    for item in image_work(&mut writer, &new) {
        assert_eq!(writer.deliver(&item).await, Step::Done);
    }
    assert_eq!(harness.port.attachments.lock().unwrap().len(), 1);
    assert!(writer.store().ledger().excluded(&key("new-call")).is_some());
}

#[tokio::test]
async fn tool_image_post_same_hash_is_sent_once_across_calls_and_restart() {
    let harness = Harness::new();
    harness.gate.acquired();
    let provider = ShadowProvider::Codex;
    for id in ["one", "two"] {
        let mut writer = harness.writer();
        let mut deriver = super::super::actor::fresh_resume::configured_deriver(
            writer.channel(),
            provider,
            writer.store().ledger(),
        );
        let data_url = format!("data:{};base64,{}", PNG.0, PNG.1);
        let rows = [
            record(
                serde_json::json!({"type":"event_msg","payload":{"type":"task_started","turn_id":id}}),
            ),
            record(serde_json::json!({"type":"response_item","payload":{
                "type":"function_call_output","call_id":id,
                "output":[{"type":"input_image","image_url":data_url}]}})),
            record(
                serde_json::json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":id}}),
            ),
        ];
        for row in &rows {
            for item in deriver.derive(row) {
                assert_eq!(writer.deliver(&item).await, Step::Done);
            }
        }
        assert!(
            writer
                .store()
                .ledger()
                .excluded(&UnitKey {
                    provider,
                    ..key(id)
                })
                .is_some()
        );
        assert_eq!(harness.port.attachments.lock().unwrap().len(), 1, "{id}");
    }
    let mut restarted = harness.writer();
    let ledger = restarted.store().ledger();
    assert_eq!(ledger.next_serial(), 1);
    assert!(matches!(
        ledger.piece(0).unwrap().outcome,
        Some(PieceOutcome::Posted(1000))
    ));
    assert!(ledger.violation().is_none());
}

#[tokio::test]
async fn tool_image_post_attachment_refusal_skips_only_that_attachment() {
    let harness = Harness::new();
    harness.gate.acquired();
    harness
        .port
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::Refused(403));
    let mut writer = harness.writer();
    for item in image_work(&mut writer, &image_row("two-images", &[PNG, JPEG])) {
        assert_eq!(writer.deliver(&item).await, Step::Done);
    }
    assert_eq!(
        writer.deliver(&piece("next", "next body")).await,
        Step::Done
    );
    drop(writer);

    let mut writer = harness.writer();
    let ledger = writer.store().ledger();
    assert!(matches!(ledger.piece(0).unwrap().outcome.as_ref(),
        Some(PieceOutcome::Unresolved(reason)) if reason == "image_refused:403"));
    assert!(matches!(
        ledger.piece(1).unwrap().outcome,
        Some(PieceOutcome::Posted(_))
    ));
    for serial in [0, 1] {
        let image = ledger.piece(serial).unwrap();
        assert_eq!(image.unit_key.kind, UnitKind::ToolImage);
        assert_eq!(ledger.excluded(&image.unit_key), Some("image_attempted"));
    }
    assert_eq!(ledger.blocked(), None);
    assert_eq!(ledger.violation(), None);
    assert_eq!(harness.alarms.taken(), []);
    let attachments = harness.port.attachments.lock().unwrap();
    assert_eq!(attachments.len(), 2);
    assert!(attachments[0].0.ends_with(".png"));
    assert!(attachments[1].0.ends_with(".jpeg"));
    assert_eq!(harness.port.posts().last().unwrap(), "next body");
}

#[tokio::test]
async fn tool_image_post_gateway_refusal_leaves_the_image_eligible() {
    let harness = Harness::new();
    let mut writer = harness.writer();
    let work = image_work(&mut writer, &image_row("waits", &[PNG]));
    assert_eq!(writer.deliver(&work[0]).await, Step::NoGateway);
    assert_eq!(writer.store().ledger().next_serial(), 0);
    assert!(harness.port.posts().is_empty());
    harness.gate.acquired();
    assert_eq!(writer.deliver(&work[0]).await, Step::Done);
    assert_eq!(harness.port.attachments.lock().unwrap().len(), 1);
}

#[test]
fn tool_image_post_open_image_closes_at_boot_without_lookup() {
    use sha2::{Digest, Sha256};

    let harness = Harness::new();
    let mut store = harness.channel();
    let sha256 = format!("{:x}", Sha256::digest(b"\x89PNG\r\n\x1a\n"));
    let unit_key = UnitKey {
        kind: UnitKind::ToolImage,
        ..unit(&format!("img:older-turn:{sha256}"))
    };
    store
        .append_ledger(LedgerEntry::Prepared {
            serial: 0,
            unit_key,
            piece_index: 0,
            payload: "same caption".into(),
            anchor_id: 100,
            epoch: 1,
            reply_to: Some(None),
            local_retry: None,
            notice_origin: None,
        })
        .unwrap();
    drop(store);
    harness.port.say(BOT, "same caption");

    let mut writer = harness.writer();
    let ledger = writer.store().ledger();
    assert!(ledger.unresolved().is_none());
    assert!(matches!(
        ledger.piece(0).unwrap().outcome,
        Some(PieceOutcome::Unresolved(_))
    ));
    assert_eq!(harness.port.history_reads.load(Ordering::SeqCst), 0);
    assert_eq!(harness.port.message_reads.load(Ordering::SeqCst), 0);
    assert_eq!(harness.alarms.taken(), []);
}
