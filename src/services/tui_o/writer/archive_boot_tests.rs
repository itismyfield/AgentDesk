use super::*;
use crate::services::tui_o::writer::{ReaderConfig, rotation::Sources};

fn codex_body(id: &str, text: &str) -> Vec<u8> {
    let value = serde_json::json!({"type":"response_item", "payload":{
        "type":"message", "role":"assistant", "id":id, "phase":"final_answer",
        "content":[{"type":"output_text", "text":text}]}});
    format!("{value}\n").into_bytes()
}

fn question() -> Vec<u8> {
    let value = serde_json::json!({"type":"event_msg", "payload":{
        "type":"item_completed", "item":{"type":"AgentMessage", "id":"call_question",
        "phase":"final_answer", "delivery":"async", "questions":[{"title":"Which scope?"}]}}});
    format!("{value}\n").into_bytes()
}

fn rendered_question(text: &str) -> Vec<u8> {
    let value = serde_json::json!({"type":"event_msg", "payload":{
        "type":"item_completed", "item":{"type":"AgentMessage", "id":"call_question",
        "phase":"final_answer", "delivery":"async",
        "questions":[{"title":"Which scope?", "options":["Local", "All"]}],
        "content":[{"type":"Text", "text":text}]}}});
    format!("{value}\n").into_bytes()
}

fn modeled_bytes(length: usize, phantom: bool) -> Vec<u8> {
    let mut bytes = if phantom { question() } else { Vec::new() };
    bytes.extend(codex_body("answer", "already completed"));
    let prefix = b"{\"type\":\"progress\",\"padding\":\"";
    let suffix = b"\"}\n";
    while bytes.len() < length {
        let remaining = length - bytes.len();
        let chunk = if remaining > 65536 + prefix.len() + suffix.len() {
            65536
        } else {
            remaining
        };
        assert!(chunk >= prefix.len() + suffix.len());
        bytes.extend(prefix);
        bytes.resize(bytes.len() + chunk - prefix.len() - suffix.len(), b'x');
        bytes.extend(suffix);
    }
    assert_eq!(bytes.len(), length);
    bytes
}

fn fixture(bytes: &[u8]) -> (Harness, PathBuf, SourceId, Arc<FakeBindings>) {
    let (h, path, source) = switched_over(b"");
    h.gate.acquired();
    std::fs::write(&path, bytes).unwrap();
    let mut capture = SourceCapture::open(source.clone(), 0).unwrap();
    let mut store = h.channel();
    while capture.captured_through() < bytes.len() as u64 {
        let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
            panic!("synthetic transcript must capture")
        };
        store.append_spool(&batch, &capture.prefix_hash()).unwrap();
    }
    store.set_binding_checkpoint(1).unwrap();
    let bindings = Arc::new(FakeBindings::new());
    let mut event = bound(
        1,
        None,
        BindingTarget::Source(source.clone()),
        BindingCause::Startup,
        None,
    );
    event.provider = ShadowProvider::Codex;
    bindings.commit(event);
    (h, path, source, bindings)
}

fn compress_missing(path: &Path, bytes: &[u8]) -> PathBuf {
    let archive = path.with_extension("jsonl.zst");
    std::fs::write(&archive, zstd::stream::encode_all(bytes, 1).unwrap()).unwrap();
    std::fs::remove_file(path).unwrap();
    archive
}

fn sources(bindings: Arc<FakeBindings>, readers: bool, absent: bool) -> Sources<FakeBindings> {
    let sources =
        Sources::new(CHANNEL, ShadowProvider::Codex, bindings).with_producer_absent(absent);
    if readers {
        sources.with_readers(ReaderConfig { dormant: true })
    } else {
        sources
    }
}

async fn observed_shape(length: usize, phantom: bool) {
    let bytes = modeled_bytes(length, phantom);
    for readers in [false, true] {
        for absent in [false, true] {
            let (h, path, source, bindings) = fixture(&bytes);
            compress_missing(&path, &bytes);
            let before = h.channel().cursor(&source).unwrap().clone();
            let mut writer = h.writer();
            let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
            let mut owed = VecDeque::new();
            let mut reader = sources(bindings.clone(), readers, absent);
            reader.resume(&mut writer, &mut deriver, &mut owed).unwrap();
            assert!(writer.store().cursor(&source).unwrap().retired);
            assert_eq!(
                writer.store().cursor(&source).unwrap().captured_through,
                before.captured_through
            );
            assert_eq!(
                writer.store().cursor(&source).unwrap().prefix_hash,
                before.prefix_hash
            );
            assert!(!deriver.has_unsealed());
            while let Some(work) = owed.pop_front() {
                writer.deliver(&work).await;
            }
            assert_eq!(h.port.posts(), ["already completed"]);
            let serial = writer.store().ledger().next_serial();
            drop((writer, reader));
            std::fs::write(
                path.with_extension("jsonl.zst"),
                b"no proof after retirement",
            )
            .unwrap();
            let mut writer = h.writer();
            let mut reader = sources(bindings, readers, absent);
            let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
            reader.resume(&mut writer, &mut deriver, &mut owed).unwrap();
            assert!(owed.is_empty(), "Posted replay must not queue a duplicate");
            assert_eq!(writer.store().ledger().next_serial(), serial);
            assert_eq!(h.port.posts(), ["already completed"]);
        }
    }
}

#[tokio::test]
async fn archive_boot_observed_small_eof_retires_and_replays_posted_once() {
    observed_shape(175451, false).await;
}

#[tokio::test]
async fn archive_boot_observed_large_phantom_retires_and_replays_posted_once() {
    observed_shape(43609627, true).await;
}

#[tokio::test]
async fn archive_boot_retires_posted_source_after_replaying_a_retired_rendered_question() {
    for readers in [false, true] {
        let previous_bytes = rendered_question("Which scope?\n- Local\n- All");
        let (h, previous_path, previous, bindings) = fixture(&previous_bytes);
        let mut writer = h.writer();
        writer.store().set_retired(&previous, true).unwrap();
        compress_missing(&previous_path, &previous_bytes);

        let (path, old) = transcript(&previous_path, "old.jsonl", "old", b"");
        let mut event = bound(
            2,
            Some(&previous),
            BindingTarget::Source(old.clone()),
            BindingCause::Startup,
            None,
        );
        event.provider = ShadowProvider::Codex;
        bindings.commit(event);
        let mut reader = sources(bindings.clone(), readers, false);
        let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
        let mut owed = VecDeque::new();
        reader.resume(&mut writer, &mut deriver, &mut owed).unwrap();
        reader.follow(&mut writer).unwrap();

        let mut bytes = b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"old-turn\"}}\n".to_vec();
        bytes.extend(codex_body("old-answer", "already posted"));
        bytes.extend(b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"old-turn\"}}\n");
        append(&path, &bytes);
        reader
            .capture(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        while let Some(work) = owed.pop_front() {
            writer.deliver(&work).await;
        }
        assert_eq!(h.port.posts(), ["already posted"]);
        let mut expected = writer.store().cursor(&old).unwrap().clone();
        assert_eq!(expected.captured_through, bytes.len() as u64);
        assert!(!expected.retired);
        drop((reader, writer, deriver));
        compress_missing(&path, &bytes);

        let mut writer = h.writer();
        let mut reader = sources(bindings.clone(), readers, false);
        let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
        reader.resume(&mut writer, &mut deriver, &mut owed).unwrap();
        expected.retired = true;
        assert_eq!(writer.store().cursor(&old), Some(&expected));
        assert!(!deriver.has_unsealed());
        assert!(owed.is_empty(), "the old reply was already durably posted");

        let (fresh_path, fresh) = transcript(&path, "fresh.jsonl", "fresh", b"");
        let mut event = bound(
            3,
            Some(&old),
            BindingTarget::Source(fresh),
            BindingCause::Startup,
            None,
        );
        event.provider = ShadowProvider::Codex;
        bindings.commit(event);
        reader.follow(&mut writer).unwrap();
        append(
            &fresh_path,
            &codex_body("fresh-answer", "first fresh reply"),
        );
        reader
            .capture(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        while let Some(work) = owed.pop_front() {
            writer.deliver(&work).await;
        }
        assert_eq!(h.port.posts(), ["already posted", "first fresh reply"]);
        assert!(h.alarms.taken().is_empty());
    }
}

#[tokio::test]
async fn restored_retired_sources_wait_for_a_proven_growing_prefix_in_both_reader_policies() {
    let initial = codex_body("before", "already captured");
    let tail = codex_body("after", "captured after regrowth");
    for (readers, missing) in [(false, false), (false, true), (true, false), (true, true)] {
        let (h, path, source, bindings) = fixture(&initial);
        let mut writer = h.writer();
        writer.store().set_retired(&source, true).unwrap();
        let aside = path.with_extension("aside");
        if missing {
            std::fs::rename(&path, &aside).unwrap();
        } else {
            std::fs::write(&path, vec![b'x'; initial.len() + tail.len()]).unwrap();
        }
        let mut reader = sources(bindings, readers, false);
        let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
        let mut owed = VecDeque::new();
        reader.resume(&mut writer, &mut deriver, &mut owed).unwrap();
        assert!(writer.store().cursor(&source).unwrap().retired);
        if missing {
            std::fs::rename(&aside, &path).unwrap();
        } else {
            assert!(reader.tend(&mut writer).is_err());
            assert!(writer.store().cursor(&source).unwrap().retired);
            std::fs::write(&path, &initial).unwrap();
        }
        append(&path, &tail);
        reader.tend(&mut writer).unwrap();
        assert!(!writer.store().cursor(&source).unwrap().retired);
        reader
            .capture(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        assert_eq!(
            writer.store().cursor(&source).unwrap().captured_through,
            (initial.len() + tail.len()) as u64
        );
        assert_eq!(
            h.alarms.taken().iter().filter(|alarm| {
                matches!(alarm, WriterAlarm::RetiredSourceGrew { source: resumed, .. } if resumed == &source)
            }).count(),
            1
        );
    }
}
