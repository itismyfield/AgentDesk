use super::*;
use crate::services::tui_o::store::spool::source_key;

fn spool_next(store: &mut ChannelStore, capture: &mut SourceCapture) {
    let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
        panic!("fixture must produce a capture batch")
    };
    assert!(!batch.records.is_empty());
    store.append_spool(&batch, &capture.prefix_hash()).unwrap();
}

#[test]
fn archive_boot_replays_later_source_announcements_before_retiring_latest_archive() {
    for readers in [false, true] {
        let (h, first_path, first, bindings) = fixture(b"");
        let second_path = first_path.with_file_name("second.jsonl");
        std::fs::write(&second_path, b"").unwrap();
        let second = source_id_for("second", &second_path).unwrap();
        let mut ordered = [first, second.clone()];
        ordered.sort_by_key(source_key);
        let [archived, later] = ordered;
        assert!(source_key(&archived) < source_key(&later));
        let mut archived_bytes = question();
        archived_bytes.extend(codex_body("completed", "already captured"));
        let unsealed = b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"item_completed\",\"item\":{\"type\":\"AgentMessage\",\"id\":\"later-unsealed\"}}}\n";
        std::fs::write(&archived.path, &archived_bytes).unwrap();
        std::fs::write(&later.path, unsealed).unwrap();
        let mut store = h.channel();
        store.attach_source(&second).unwrap();
        for source in [&archived, &later] {
            let mut capture = SourceCapture::open(source.clone(), 0).unwrap();
            spool_next(&mut store, &mut capture);
        }
        for (seq, source) in [(2, second), (3, archived.clone())] {
            let mut event = bound(
                seq,
                None,
                BindingTarget::Source(source),
                BindingCause::Startup,
                None,
            );
            event.provider = ShadowProvider::Codex;
            bindings.commit(event);
        }
        store.set_binding_checkpoint(3).unwrap();
        let before = store.cursor(&archived).unwrap().clone();
        assert!(store.rotation().unwrap().links.is_empty());
        drop(store);
        compress_missing(&archived.path, &archived_bytes);
        let mut writer = h.writer();
        let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
        let result = sources(bindings, readers, true).resume(
            &mut writer,
            &mut deriver,
            &mut VecDeque::new(),
        );
        assert!(
            matches!(result, Err(WriterAlarm::HaltedMissingSource { .. })),
            "later source debt must hold latest archive: {readers} {result:?}"
        );
        assert!(deriver.has_unsealed(), "every source must have replayed");
        assert_eq!(writer.store().cursor(&archived), Some(&before));
        assert!(h.port.posts().is_empty());
    }
}
