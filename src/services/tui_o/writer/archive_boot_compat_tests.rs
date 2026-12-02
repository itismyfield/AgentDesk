use super::*;
use crate::services::tui_o::store::ledger::PieceOutcome;
use crate::services::tui_o::writer::test_support::writer_over;
use std::sync::atomic::Ordering;

#[tokio::test(start_paused = true)]
async fn archive_boot_keeps_unposted_segments_without_gateway_then_collects_after_delivery() {
    for lost in [false, true] {
        let mut bytes = question();
        let (h, path, source, bindings) = fixture(&bytes);
        let mut store = h.channel();
        store.set_limits_for_test(1, u64::MAX);
        let cursor = store.cursor(&source).unwrap().clone();
        let mut capture =
            SourceCapture::reopen(source.clone(), cursor.captured_through, &cursor.prefix_hash)
                .unwrap();
        for (id, text) in [
            ("first", "first waiting reply"),
            ("second", "second waiting reply"),
        ] {
            let row = codex_body(id, text);
            append(&path, &row);
            bytes.extend(row);
            let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
                panic!("fixture must produce a capture batch");
            };
            store.append_spool(&batch, &capture.prefix_hash()).unwrap();
        }
        assert_eq!(store.retained_segments(&source), 3);
        assert!(store.ledger().gc_segments(&source).is_empty());
        drop(capture);
        compress_missing(&path, &bytes);
        if lost {
            h.gate.lost();
        } else {
            h.gate.uncertain();
        }

        let assert_waiting = || {
            assert!(h.port.posts().is_empty(), "no gateway permit: lost={lost}");
            let waiting = h.channel();
            assert!(waiting.cursor(&source).unwrap().retired);
            assert_eq!(waiting.ledger().next_serial(), 0);
            assert_eq!(waiting.retained_segments(&source), 3);
            assert!(waiting.ledger().gc_segments(&source).is_empty());
        };
        let (stop, task) = spawn_with(
            writer_over(&h, store),
            ShadowProvider::Codex,
            bindings.clone(),
        );
        polls(3).await;
        assert!(!task.is_finished(), "the archived reader must resume");
        assert_waiting();
        halt(stop, task).await;

        let (stop, task) = spawn_with(h.writer(), ShadowProvider::Codex, bindings.clone());
        polls(3).await;
        assert!(!task.is_finished(), "the restarted reader must resume");
        assert_waiting();
        let (release_post, hold_post) = tokio::sync::oneshot::channel();
        h.port.lazy.store(true, Ordering::SeqCst);
        *h.port.hold.lock().unwrap() = Some(hold_post);
        h.gate.reacquired().unwrap();
        polls(3).await;
        assert_eq!(*h.port.started.lock().unwrap(), ["http"]);
        let sending = h.channel();
        assert_eq!(sending.ledger().unresolved().unwrap().0, 0);
        assert_eq!(sending.retained_segments(&source), 3);
        assert!(sending.ledger().gc_segments(&source).is_empty());
        release_post.send(()).unwrap();

        polls(4).await;
        let expected = ["first waiting reply", "second waiting reply"];
        assert_eq!(h.port.posts(), expected);
        let collected = h.channel();
        assert_eq!(collected.ledger().next_serial(), 2);
        assert_eq!(collected.retained_segments(&source), 1);
        assert_eq!(collected.ledger().gc_segments(&source).len(), 2);
        assert!(collected.ledger().unresolved().is_none());
        assert!(collected.ledger().violation().is_none());
        for serial in 0..2 {
            assert!(matches!(
                collected.ledger().piece(serial).unwrap().outcome,
                Some(PieceOutcome::Posted(_))
            ));
        }
        halt(stop, task).await;

        let (stop, task) = spawn_with(h.writer(), ShadowProvider::Codex, bindings);
        polls(3).await;
        assert_eq!(h.port.posts(), expected);
        assert_eq!(h.channel().ledger().next_serial(), 2);
        assert_eq!(h.channel().retained_segments(&source), 1);
        halt(stop, task).await;
    }
}
