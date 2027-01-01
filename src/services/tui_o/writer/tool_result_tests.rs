use super::super::tool_images::DEFAULT_IMAGE_LABEL;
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

fn interrupted_tool_result_rows() -> [CapturedRecord; 2] {
    let user = |text: &str| {
        record(serde_json::json!({"type":"user", "message":{"content":[
        {"type":"tool_result", "tool_use_id":"t", "is_error":true, "content":text}]}}))
    };
    [
        user("[Tool call interrupted: the session ended before this call's result was recorded]"),
        user("Exit code 137"),
    ]
}

#[tokio::test]
async fn interrupt_placeholder_then_real_tool_result_keeps_the_writer_running_across_replay() {
    let rows = interrupted_tool_result_rows();
    let harness = Harness::new();
    harness.gate.acquired();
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
                tool_card_members: Vec::new(),
                reply_to: None,
                summary: None,
                notice_origin: None,
                serial: 0,
                unit_key: key("legacy"),
                piece_index: 0,
                payload: "legacy private traceback".into(),
                anchor_id: 100,
                epoch: 1,
                nonce: None,
                local_retry: Some(LocalRetryMark::Budget),
            })
            .unwrap();
        let outcome = match case {
            "budget" => Some(LedgerEntry::NotFound { serial: 0 }),
            "posted" => Some(LedgerEntry::Posted {
                serial: 0,
                msg_id: 999,
                tool_card_members: Vec::new(),
                confirmation: None,
                settled_coord: None,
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
            tool_card_members: Vec::new(),
            unit_key: key("legacy"),
            index: 0,
            payload: "legacy private traceback".into(),
            summary: None,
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
                    .retry_local_with_boot_hold(Utc::now() + chrono::Duration::days(1), false)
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
const RESIZED: (&str, &str) = ("image/png", "iVBORw0KGgpyZXNpemVk");
const PLOT: (&str, &str) = ("image/png", "iVBORw0KGgpuZXc=");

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
    assert_eq!(writer.posts_in_flight(), Some(1));
    assert_eq!(Harness::new().writer().posts_in_flight(), Some(0));
    for item in image_work(&mut writer, &new) {
        assert_eq!(writer.deliver(&item).await, Step::Done);
    }
    assert_eq!(harness.port.attachments.lock().unwrap().len(), 1);
    assert!(writer.store().ledger().excluded(&key("new-call")).is_some());
}

#[tokio::test]
async fn an_unsent_image_is_uploaded_after_a_restart_unless_it_was_excluded() {
    let mut uploads = Vec::new();
    for excluded in [false, true] {
        let harness = Harness::new();
        harness.gate.acquired();
        (harness.port.replies.lock().unwrap()).push_back(Reply::NotSent);
        let row = image_row("outage", &[PNG]);
        let mut writer = harness.writer();
        let work = image_work(&mut writer, &row);
        let image = work.first().expect("the row owes an image");
        assert_eq!(writer.deliver(image).await, Step::LeaseBusy);
        if excluded {
            let Derived::Image(piece, _) = image else {
                unreachable!()
            };
            writer
                .store()
                .append_ledger(LedgerEntry::Excluded {
                    unit_key: piece.unit_key.clone(),
                    reason: "output_expired".into(),
                    settled_coord: None,
                })
                .unwrap();
        }
        drop(writer);
        age_ledger_past_resend_wait(&harness);

        let mut writer = harness.writer();
        let mut owed = image_work(&mut writer, &row);
        if !excluded {
            super::super::replay::filter(writer.store().ledger(), |keep| {
                owed.retain(|item| keep(item))
            });
        }
        for _ in 0..2 {
            for item in &owed {
                assert_eq!(writer.deliver(item).await, Step::Done);
            }
        }
        let attempts = harness.port.attachments.lock().unwrap().len();
        let shown = harness.port.history.lock().unwrap().len();
        uploads.push((attempts, shown));
    }
    assert_eq!(uploads, [(2, 1), (1, 0)]);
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
async fn codex_view_image_of_a_resized_upload_is_not_reposted() {
    use serde_json::json;

    let harness = Harness::new();
    harness.gate.acquired();
    let provider = ShadowProvider::Codex;
    let source = SourceId {
        session_id: "session".into(),
        path: "session.jsonl".into(),
        dev: 1,
        ino: 1,
    };
    let upload = b"\x89PNG\r\n\x1a\n";
    use crate::services::cluster::attachment_transfer::{
        ATTACHMENT_BUNDLE_V1, AttachmentBundleV1, AttachmentEntryV1, AttachmentMessageIdentity,
        attachment_sha256_hex, materialize, staged, uploads::Upload, validate_attachment_bundle_v1,
    };

    let sha256 = attachment_sha256_hex(upload);
    let identity = AttachmentMessageIdentity {
        provider: "codex".into(),
        channel_id: CHANNEL.to_string(),
        user_msg_id: "8964".into(),
    };
    let bundle = validate_attachment_bundle_v1(
        AttachmentBundleV1 {
            version: ATTACHMENT_BUNDLE_V1,
            identity: identity.clone(),
            source_attachment_count: 1,
            entries: vec![AttachmentEntryV1 {
                filename: "original.png".into(),
                sha256: sha256.clone(),
                bytes: upload.to_vec(),
            }],
        },
        &identity,
    )
    .unwrap();
    let reference = staged::save(bundle).await.unwrap();
    let materialized = materialize::prepare(&[Upload::Staged(reference)], None)
        .await
        .unwrap();
    let input = &materialized.records[0];
    let uploaded = input.split_once(" → ").unwrap().1;
    let uploaded = uploaded.rsplit_once(" (").unwrap().0;
    let turn = |kind, id| json!({"type":"event_msg","payload":{"type":kind,"turn_id":id}});
    let call = |id: &str, path: &str| {
        json!({"type":"response_item","payload":{
        "type":"function_call","id":format!("item-{id}"),"call_id":id,
        "name":"view_image","arguments":json!({"path":path}).to_string()}})
    };
    let output = |kind: &str, id: &str, images: &[(&str, &str)]| {
        let images: Vec<_> = images
            .iter()
            .map(|(mime, base64)| {
                json!({"type":"input_image","image_url":format!("data:{mime};base64,{base64}")})
            })
            .collect();
        json!({"type":"response_item","payload":{"type":kind,"call_id":id,"output":images}})
    };
    let script = format!(
        "image(await tools.view_image({{path:{uploaded:?}}}));\nimage(await tools.view_image({{path:'/tmp/plot.png'}}));"
    );
    let reversed = format!(
        "const old = await tools.view_image({{path:{uploaded:?}}});\nconst plot = await tools.view_image({{path:'/tmp/new.png'}});\nimage(plot);\nimage(old.image_url);"
    );
    let looped = format!(
        "const all = await Promise.all([tools.view_image({{path:{uploaded:?}}}), tools.view_image({{path:{uploaded:?}}})]);\nfor (const one of all) image(one);"
    );
    let exec = |id: &str, script: &str| {
        json!({"type":"response_item","payload":{"type":"custom_tool_call",
            "id":format!("item-{id}"),"call_id":id,"name":"exec","input":script}})
    };
    let rows = [
        turn("task_started", "upload-turn"),
        json!({"type":"response_item","payload":{"type":"message","role":"user",
            "content":[{"type":"input_text","text":input}]}}),
        call("upload", uploaded),
        output("function_call_output", "upload", &[RESIZED]),
        call("new", "/tmp/generated.jpeg"),
        output("function_call_output", "new", &[JPEG]),
        exec("script", &script),
        output("custom_tool_call_output", "script", &[RESIZED, PNG]),
        exec("reversed", &reversed),
        output("custom_tool_call_output", "reversed", &[PLOT, RESIZED]),
        exec("looped", &looped),
        output("custom_tool_call_output", "looped", &[RESIZED, RESIZED]),
        turn("task_complete", "upload-turn"),
    ]
    .map(record);
    let mut offset = 0;
    let rows = rows.map(|mut row| {
        row.start += offset;
        row.end += offset;
        offset = row.end;
        row
    });

    for _ in 0..2 {
        let mut writer = harness.writer();
        let mut deriver = super::super::actor::fresh_resume::configured_deriver(
            CHANNEL,
            provider,
            writer.store().ledger(),
        );
        deriver.enter_source(&source);
        for row in &rows {
            for item in derive_scoped_output(&mut deriver, &source, row) {
                assert_eq!(writer.deliver(&item).await, Step::Done);
            }
        }
        for id in ["upload", "new", "script", "reversed", "looped"] {
            assert_eq!(
                writer.store().ledger().excluded(&UnitKey {
                    provider,
                    ..key(id)
                }),
                Some(super::super::pieces::TOOL_RESULT_INTERNAL)
            );
        }
        let attachments = harness.port.attachments.lock().unwrap();
        let posted: Vec<_> = attachments.iter().map(|sent| sent.1.as_slice()).collect();
        let plot = b"\x89PNG\r\n\x1a\nnew";
        let posts = harness.port.posts();
        let captions: Vec<_> = posts
            .iter()
            .filter(|p| p.starts_with("-# 🖼️ "))
            .map(String::as_str)
            .collect();
        let default_caption = format!("-# 🖼️ {DEFAULT_IMAGE_LABEL}");
        assert_eq!(
            captions,
            [
                default_caption.as_str(),
                r"-# 🖼️ view\_image · view\_image",
                r"-# 🖼️ view\_image · view\_image"
            ]
        );
        assert_eq!(posted, [&b"\xff\xd8\xff"[..], &upload[..], &plot[..]]);
    }
}

#[tokio::test]
async fn claude_read_of_a_resized_mid_turn_upload_is_not_reposted() {
    use serde_json::json;

    let harness = Harness::new();
    harness.gate.acquired();
    let source = SourceId {
        session_id: "session".into(),
        path: "session.jsonl".into(),
        dev: 1,
        ino: 1,
    };
    let uploads = crate::services::runtime_store::discord_uploads_root().unwrap();
    let uploaded = uploads.join(CHANNEL.to_string()).join("1_photo.png");
    let elsewhere = uploads.join("1").join("1_photo.jpeg");
    let read = |id: &str, path: &std::path::Path| {
        record(
            json!({"type":"assistant","uuid":format!("row-{id}"),"apiBlockIndex":0,
            "message":{"id":format!("msg-{id}"),"content":[{"type":"tool_use","id":id,
            "name":"Read","input":{"file_path":path}}]}}),
        )
    };
    let prompt = format!(
        "[File uploaded] \"photo.png\" → {} (9 bytes)",
        uploaded.display()
    );
    let mut offset = 0;
    let rows = [
        record(
            json!({"type":"attachment","uuid":"queued","attachment":{"type":"queued_command",
            "prompt":prompt,"commandMode":"prompt","origin":{"kind":"human"}}}),
        ),
        read("upload", &uploaded),
        read("elsewhere", &elsewhere),
        image_row("upload", &[RESIZED]),
        image_row("elsewhere", &[JPEG]),
    ]
    .map(|mut row| {
        row.start += offset;
        row.end += offset;
        offset = row.end;
        row
    });
    for _ in 0..2 {
        let mut writer = harness.writer();
        let mut deriver = super::super::actor::fresh_resume::configured_deriver(
            CHANNEL,
            ShadowProvider::Claude,
            writer.store().ledger(),
        );
        deriver.enter_source(&source);
        for row in &rows {
            for item in derive_scoped_output(&mut deriver, &source, row) {
                assert_eq!(writer.deliver(&item).await, Step::Done);
            }
        }
        for id in ["upload", "elsewhere"] {
            assert!(writer.store().ledger().excluded(&key(id)).is_some());
        }
        let attachments = harness.port.attachments.lock().unwrap();
        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0].1.as_slice(), b"\xff\xd8\xff");
    }
}

#[tokio::test]
async fn private_read_before_a_restart_never_posts_the_returned_image() {
    use serde_json::json;

    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let private = crate::runtime_layout::private_images_dir(root.path());
    let public = private.with_file_name("private_images2");
    std::fs::create_dir_all(&private).unwrap();
    std::fs::create_dir_all(&public).unwrap();
    let (hidden, copy) = (private.join("shot.jpg"), public.join("shot.jpg"));
    std::fs::write(&hidden, b"\xff\xd8\xff").unwrap();
    std::fs::copy(&hidden, &copy).unwrap();
    #[cfg(unix)]
    let opened = {
        let link = public.join("link.jpg");
        std::os::unix::fs::symlink(&hidden, &link).unwrap();
        link
    };
    #[cfg(not(unix))]
    let opened = hidden.clone();
    let harness = Harness::new();
    harness.gate.acquired();
    let source = SourceId {
        session_id: "session".into(),
        path: "session.jsonl".into(),
        dev: 1,
        ino: 1,
    };
    let read = |id: &str, path: &std::path::Path| {
        record(
            json!({"type":"assistant","uuid":format!("row-{id}"),"apiBlockIndex":0,
        "message":{"id":format!("msg-{id}"),"content":[{"type":"tool_use","id":id,
        "name":"Read","input":{"file_path":path}}]}}),
        )
    };
    let mut offset = 0;
    let rows = [
        read("private", &opened),
        image_row("private", &[JPEG]),
        read("public", &copy),
        image_row("public", &[JPEG]),
    ]
    .map(|mut row| {
        row.start += offset;
        row.end += offset;
        offset = row.end;
        row
    });
    for (phase, span) in [
        (0, &rows[..1]),
        (1, &rows[1..2]),
        (2, &rows[2..]),
        (3, &rows[..]),
    ] {
        let mut writer = harness.writer();
        let mut deriver = super::super::actor::fresh_resume::configured_deriver(
            CHANNEL,
            ShadowProvider::Claude,
            writer.store().ledger(),
        );
        deriver.enter_source(&source);
        for row in span {
            for item in derive_scoped_output(&mut deriver, &source, row) {
                assert_eq!(writer.deliver(&item).await, Step::Done);
            }
        }
        if phase == 0 {
            std::fs::remove_file(&opened).unwrap();
        }
        let attachments = harness.port.attachments.lock().unwrap();
        assert_eq!(attachments.len(), usize::from(phase >= 2));
        if phase >= 2 {
            assert_eq!(attachments[0].1.as_slice(), b"\xff\xd8\xff");
        }
    }
}

#[tokio::test]
async fn codex_private_image_stays_off_the_channel_through_variables_and_waits() {
    use serde_json::json;

    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let private = crate::runtime_layout::private_images_dir(root.path());
    let public = private.with_file_name("private_images2");
    std::fs::create_dir_all(&private).unwrap();
    std::fs::create_dir_all(&public).unwrap();
    let (hidden, copy) = (private.join("shot.jpg"), public.join("shot.jpg"));
    std::fs::write(&hidden, b"\xff\xd8\xff").unwrap();
    std::fs::copy(&hidden, &copy).unwrap();
    #[cfg(unix)]
    let opened = {
        let link = public.join("link.jpg");
        std::os::unix::fs::symlink(&hidden, &link).unwrap();
        link
    };
    #[cfg(not(unix))]
    let opened = hidden.clone();
    let harness = Harness::new();
    harness.gate.acquired();
    let source = SourceId {
        session_id: "session".into(),
        path: "session.jsonl".into(),
        dev: 1,
        ino: 1,
    };
    let item = |payload| json!({"type":"response_item","payload":payload});
    let exec = |id: &str, script: String| {
        item(
            json!({"type":"custom_tool_call","id":format!("item-{id}"),"call_id":id,
            "name":"exec","input":script}),
        )
    };
    let function = |id: &str, name: &str, arguments: serde_json::Value| {
        item(
            json!({"type":"function_call","id":format!("item-{id}"),"call_id":id,
            "name":name,"arguments":arguments.to_string()}),
        )
    };
    let wait = |id: &str, cell: &str| function(id, "wait", json!({"cell_id":cell}));
    let output = |kind: &str, id: &str, status: &str, image: Option<(&str, &str)>| {
        let mut parts = vec![json!({"type":"input_text",
            "text":format!("{status}\nWall time 10.0 seconds\nOutput:\n")})];
        parts.extend(image.map(|(mime, data)| {
            json!({"type":"input_image","image_url":format!("data:{mime};base64,{data}")})
        }));
        item(json!({"type":kind,"call_id":id,"output":parts}))
    };
    let (script_end, wait_end) = ("custom_tool_call_output", "function_call_output");
    let done = "Script completed";
    let by_variable = |path: &std::path::Path| {
        format!("const path = {path:?};\nimage(await tools.view_image({{path}}));")
    };
    let literal =
        |path: &std::path::Path| format!("image(await tools.view_image({{path:{path:?}}}));");
    let shadowed = format!(
        "const path = {copy:?};\nawait Promise.all([{opened:?}].map(async (path) => image(await tools.view_image({{path}}))));"
    );
    let aliased = format!(
        "const shot = {copy:?};\nconst file = shot;\nimage(await tools.view_image({{path: file}}));"
    );
    let template_brace = format!("text(`${{\"{{\"}}`);\n{}", literal(&opened));
    let template_call = format!("text(`${{image(await tools.view_image({{path:{opened:?}}}))}}`);");
    let conditional_in = format!(
        "const path = {copy:?} in {{}} ? {copy:?} : {opened:?};\nimage(await tools.view_image({{path}}));"
    );
    let (slow, plain) = (
        "Script running with cell ID 7",
        "Script running with cell ID 8",
    );
    let mut offset = 0;
    let rows = [
        json!({"type":"turn_context","payload":{"cwd":public}}),
        exec("variable", by_variable(&opened)),
        output(script_end, "variable", done, Some(JPEG)),
        exec("slow", literal(&hidden)),
        output(script_end, "slow", slow, None),
        wait("slow-first", "7"),
        output(wait_end, "slow-first", slow, None),
        wait("slow-last", "7"),
        output(wait_end, "slow-last", done, Some(JPEG)),
        exec("public", by_variable(&copy)),
        output(script_end, "public", done, Some(PNG)),
        exec("shadowed", shadowed),
        output(script_end, "shadowed", done, Some(JPEG)),
        exec("aliased", aliased),
        output(script_end, "aliased", done, Some(PNG)),
        exec("commented", format!("// view_image\n{}", literal(&copy))),
        output(script_end, "commented", done, Some(PNG)),
        exec("template_brace", template_brace),
        output(script_end, "template_brace", done, Some(JPEG)),
        exec("template_call", template_call),
        output(script_end, "template_call", done, Some(JPEG)),
        exec("conditional_in", conditional_in),
        output(script_end, "conditional_in", done, Some(JPEG)),
        exec("plain", literal(&copy)),
        output(script_end, "plain", plain, None),
        wait("plain-last", "8"),
        output(wait_end, "plain-last", done, Some(RESIZED)),
        function("relative", "view_image", json!({"path":"shot.jpg"})),
        output(wait_end, "relative", done, Some(PLOT)),
    ]
    .map(record)
    .map(|mut row| {
        row.start += offset;
        row.end += offset;
        offset = row.end;
        row
    });
    for span in [&rows[..5], &rows[..], &rows[..]] {
        let mut writer = harness.writer();
        let mut deriver = super::super::actor::fresh_resume::configured_deriver(
            CHANNEL,
            ShadowProvider::Codex,
            writer.store().ledger(),
        );
        deriver.enter_source(&source);
        for row in span {
            for item in derive_scoped_output(&mut deriver, &source, row) {
                assert_eq!(writer.deliver(&item).await, Step::Done);
            }
        }
        let attachments = harness.port.attachments.lock().unwrap();
        let posted: Vec<_> = attachments.iter().map(|sent| sent.1.as_slice()).collect();
        let png = b"\x89PNG\r\n\x1a\n";
        let expected = [
            &png[..],
            b"\x89PNG\r\n\x1a\nresized",
            b"\x89PNG\r\n\x1a\nnew",
        ];
        assert_eq!(posted, expected[..if span.len() == 5 { 0 } else { 3 }]);
    }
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
        Some(PieceOutcome::Unresolved(reason)) if reason.as_str() == "image_refused:403"));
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
    let default_caption = format!("-# 🖼️ {DEFAULT_IMAGE_LABEL}");
    assert_eq!(
        harness.port.posts(),
        [default_caption.as_str(), &default_caption, "next body"]
    );
}

#[tokio::test]
async fn first_image_attempt_crash_keeps_the_second_image_owed() {
    use crate::services::tui_o::store::ledger::SettledCoord;

    let harness = Harness::new();
    harness.gate.acquired();
    let row = image_row("two-images-before-crash", &[PNG, JPEG]);
    let source = SourceId {
        session_id: "image-source".into(),
        path: harness._runtime.path().join("images.jsonl"),
        dev: 1,
        ino: 2,
    };
    let coord = SettledCoord::new(source, row.start..row.end);
    let mut writer = harness.writer();
    let work: Vec<_> = image_work(&mut writer, &row)
        .into_iter()
        .filter(|item| matches!(item, Derived::Image(..)))
        .collect();
    assert_eq!(work.len(), 2);
    assert_eq!(
        writer.deliver_at(&work[0], Some(coord.clone())).await,
        Step::Done
    );
    drop(writer);
    let path = ledger_path(&harness);
    let bytes = std::fs::read(&path).unwrap();
    let (mut end, mut found) = (0, false);
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        end += line.len();
        let parsed: serde_json::Value = serde_json::from_slice(line).unwrap();
        let entry = &parsed["entry"];
        if entry["reason"] == "image_attempted" {
            assert!(entry.get("settled_coord").is_none());
            found = true;
            break;
        }
    }
    assert!(found);
    std::fs::write(&path, &bytes[..end]).unwrap();
    harness.port.attachments.lock().unwrap().clear();

    let mut writer = harness.writer();
    for item in image_work(&mut writer, &row) {
        assert_eq!(
            writer.deliver_at(&item, Some(coord.clone())).await,
            Step::Done
        );
    }
    let attachments = harness.port.attachments.lock().unwrap();
    assert_eq!(attachments.len(), 1);
    assert!(attachments[0].0.ends_with(".jpeg"));
    let entries = std::fs::read_to_string(path).unwrap();
    assert!(
        entries
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .any(|line| line["entry"]["type"] == "posted"
                && line["entry"]["settled_coord"].is_object())
    );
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
            tool_card_members: Vec::new(),
            serial: 0,
            unit_key,
            piece_index: 0,
            payload: "same caption".into(),
            anchor_id: 100,
            epoch: 1,
            reply_to: Some(None),
            nonce: None,
            local_retry: None,
            summary: None,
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

#[test]
fn tool_image_post_open_image_does_not_defer_posted_body_replay() {
    use super::super::rotation::Owe;

    let harness = Harness::new();
    let mut store = harness.channel();
    let mut body = piece("already-posted", "posted");
    let Derived::Piece(body_work) = &mut body else {
        panic!("expected a body piece");
    };
    body_work.unit_key.provider = ShadowProvider::Codex;
    let body_key = body_work.unit_key.clone();
    let image_key = crate::services::tui_o::shadow::UnitKey {
        kind: crate::services::tui_o::shadow::UnitKind::ToolImage,
        native_key: "image:open".into(),
        ..body_key.clone()
    };
    for (serial, unit_key, anchor_id) in [(0, body_key, 100), (1, image_key, 1000)] {
        store
            .append_ledger(LedgerEntry::Prepared {
                tool_card_members: Vec::new(),
                serial,
                unit_key,
                piece_index: 0,
                reply_to: Some(None),
                nonce: None,
                local_retry: None,
                summary: None,
                notice_origin: None,
                anchor_id,
                epoch: 1,
                payload: "posted".into(),
            })
            .unwrap();
        if serial == 0 {
            store
                .append_ledger(LedgerEntry::Posted {
                    serial,
                    msg_id: 1000,
                    tool_card_members: Vec::new(),
                    confirmation: None,
                    settled_coord: None,
                })
                .unwrap();
        }
    }
    let mut owed = VecDeque::from([body]);
    let summary = owed.finish_replay(store.ledger());
    assert!(!summary.deferred);
    assert_eq!(summary.posted, 1);
    assert!(
        owed.is_empty(),
        "posted body is not replayed after an open image"
    );
}

#[test]
fn proven_inner_tool_result_images_and_answer_survive_every_card_level() {
    use crate::services::tui_o::store::tool_card_switch::Level;
    for level in [Level::Detail, Level::Minimal, Level::Off] {
        let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude)
            .with_tool_cards(pieces::ToolCardInputs {
                known: Default::default(),
                recorded_cards: Default::default(),
                switch: std::sync::Arc::new(move || level),
            })
            .with_tool_images(Default::default());
        let mut work = Vec::new();
        for row in [
            record(serde_json::json!({
                "type":"assistant","uuid":"root","apiBlockIndex":0,
                "message":{"id":"root","content":[{"type":"tool_use","id":"root","name":"REPL","input":{}}]}
            })),
            record(serde_json::json!({"type":"data-flow-records","records":[
                {"tool_use_id":"root","inner_call_index":0,"tool_name":"Bash"}
            ]})),
            record(serde_json::json!({
                "type":"assistant","uuid":"inner","apiBlockIndex":0,"isVirtual":true,
                "message":{"id":"inner","content":[{"type":"tool_use","id":"inner","name":"Bash","input":{"description":"Plot totals"}}]}
            })),
            image_row("inner", &[PNG]),
            result("root", serde_json::json!("PRIVATE_RESULT"), false),
            record(serde_json::json!({
                "type":"assistant","uuid":"answer","apiBlockIndex":0,
                "message":{"id":"answer","content":[{"type":"text","text":"visible answer"}]}
            })),
        ] {
            work.extend(deriver.derive(&row));
        }
        assert_eq!(
            work.iter()
                .filter_map(|part| match part {
                    Derived::Image(piece, _) => Some(piece.payload.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            ["-# 🖼️ Plot totals"]
        );
        assert!(work.iter().any(
            |part| matches!(part, Derived::Piece(piece) if piece.payload == "visible answer")
        ));
        assert!(!work.iter().any(
            |part| matches!(part, Derived::Piece(piece) if piece.payload.contains("PRIVATE_RESULT"))
        ));
        let cards: Vec<_> = work
            .iter()
            .filter_map(|work| match work {
                Derived::Piece(piece) if piece.unit_key.native_key.ends_with("#card") => {
                    Some(&piece.payload)
                }
                _ => None,
            })
            .collect();
        assert_eq!(cards.len(), usize::from(level != Level::Off));
        if level == Level::Minimal {
            assert_eq!(cards[0].lines().count(), 1);
        }
    }
}
