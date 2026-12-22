//! Unknown hot replacements open only with content continuity and a durable output anchor.
#[cfg(test)]
#[path = "claude_idle_o_host_fixture_tests.rs"]
pub(crate) mod fixture;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::tui_o::shadow::ShadowProvider;
use crate::services::tui_o::store::rotation::Boundary;
use crate::services::tui_o::writer::host::{self, HostParts, Readiness};
use fixture::*;
#[path = "claude_idle_o_late_hook_tests.rs"]
mod late_hook;
use std::sync::Arc;
use std::time::Duration;

fn prefix(f: &Fixture) -> String {
    record(&f.pane.b, "a1", "2026-10-01T02:00:00Z", "A_BODY", false)
}

fn spool_versions(f: &Fixture, relabel: Option<u32>) -> Vec<u32> {
    let spool = f
        .root
        .join("o_store")
        .join(f.pane.channel.get().to_string())
        .join("spool");
    let mut versions = Vec::new();
    for entry in std::fs::read_dir(spool).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|value| value.to_str()) != Some("seg") {
            continue;
        }
        let bytes = std::fs::read(&path).unwrap();
        let split = bytes.iter().position(|byte| *byte == b'\n').unwrap();
        let mut header: serde_json::Value = serde_json::from_slice(&bytes[..split]).unwrap();
        if let Some(version) = relabel {
            header["identity_version"] = version.into();
            let mut rewritten = serde_json::to_vec(&header).unwrap();
            rewritten.extend_from_slice(&bytes[split..]);
            std::fs::write(path, rewritten).unwrap();
        }
        versions.push(header["identity_version"].as_u64().unwrap() as u32);
    }
    versions.sort_unstable();
    versions
}

#[test]
fn visible_thinking_realtime_idle_and_rewind_recovery_post_once() {
    run(async |f| {
        use crate::services::agent_protocol::{RuntimeHandoffKind, StreamMessage};
        use crate::services::tui_o::cutover::{BodyClaim, BodySend, claim_then_send};
        let _owned = crate::services::tui_o::cutover::test_override::force_channels(&[(
            f.pane.channel.get(),
            RuntimeHandoffKind::ClaudeTui,
        )]);
        f.initialize(0);
        f.gate.acquired();
        let mut engine = f.engine();
        engine.capture().unwrap();
        engine.deliver(20).await;
        assert_eq!(f.posts(), ["A_BODY"]);
        let old = [
            serde_json::json!({"type":"user", "sessionId":f.pane.a,
                "uuid":"old-user", "parentUuid":"a1", "message":{"content":"old prompt"}}),
            serde_json::json!({"type":"assistant", "sessionId":f.pane.a,
                "uuid":"old-answer", "parentUuid":"old-user", "apiBlockIndex":0,
                "message":{"id":"old-answer", "content":[{"type":"text", "text":"OLD_BRANCH"}]}}),
            serde_json::json!({"type":"assistant", "sessionId":f.pane.a,
                "uuid":"empty-thinking", "apiBlockIndex":0,
                "message":{"id":"empty-thinking", "content":[
                    {"type":"thinking", "thinking":"", "signature":"EMPTY_SIGNATURE"},
                    {"type":"thinking", "signature":"ONLY_SIGNATURE"},
                    {"type":"thinking", "thinking":"  \n  ", "signature":"BLANK_SIGNATURE"},
                    {"type":"redacted_thinking", "data":"REDACTED_PAYLOAD"}]}}),
        ];
        append(
            &f.pane.path,
            &old.iter().map(|row| format!("{row}\n")).collect::<String>(),
        );
        engine.capture().unwrap();
        engine.deliver(20).await;
        assert_eq!(
            f.posts(),
            ["A_BODY", "OLD_BRANCH"],
            "empty thinking and signatures must never post"
        );
        let branch_start = std::fs::metadata(&f.pane.path).unwrap().len();
        let rows = [
            serde_json::json!({"type":"user", "sessionId":f.pane.a,
                "uuid":"rewind-user", "parentUuid":"a1",
                "message":{"content":"synthetic rewind prompt"}}),
            serde_json::json!({"type":"assistant", "sessionId":f.pane.a,
                "uuid":"rewind-answer", "parentUuid":"rewind-user", "apiBlockIndex":0,
                "message":{"id":"rewind-answer", "content":[
                    {"type":"thinking", "thinking":"BRANCH_THOUGHT", "signature":"PRIVATE_SIGNATURE"},
                    {"type":"text", "text":"BRANCH_TEXT"},
                    {"type":"thinking", "thinking":"", "signature":"EMPTY_SIGNATURE"},
                    {"type":"thinking", "signature":"ONLY_SIGNATURE"},
                    {"type":"redacted_thinking", "data":"REDACTED_PAYLOAD"}]}}),
            serde_json::json!({"type":"result", "result":""}),
        ];
        let tail: String = rows.iter().map(|row| format!("{row}\n")).collect();
        append(&f.pane.path, &tail);
        engine.capture().unwrap();
        drop(engine);
        assert_eq!(spool_versions(&f, Some(5)), [5]);
        let mut recovered = f.engine();
        recovered.deliver(20).await;
        assert_eq!(
            f.posts(),
            ["A_BODY", "OLD_BRANCH", "BRANCH_TEXT"],
            "v5 replay must recover text without backfilling historical thinking"
        );

        let mut buffer = tail.clone();
        let mut response = String::new();
        let mut state = crate::services::session_backend::StreamLineState::new();
        let mut tools =
            crate::services::discord::turn_finalizer::transcript_lines::WatcherToolState::new();
        crate::services::discord::turn_finalizer::transcript_lines::process_watcher_lines(
            &mut buffer,
            &mut state,
            &mut response,
            &mut tools,
        );
        assert_eq!(response, "BRANCH_THOUGHTBRANCH_TEXT", "realtime body order");
        let (tx, rx) = std::sync::mpsc::channel();
        let read = crate::services::session_backend::read_claude_tui_output_file_until_result_with_harvest(
            f.pane.path.to_str().unwrap(), branch_start, tx, None,
            crate::services::provider::SessionProbe::process(|| true),
        ).unwrap();
        assert!(read.1.decoded_terminal);
        let idle_bodies: Vec<_> = rx
            .try_iter()
            .filter_map(|message| match message {
                StreamMessage::Text { content } => Some(content),
                _ => None,
            })
            .collect();
        assert_eq!(
            idle_bodies,
            ["BRANCH_THOUGHT", "BRANCH_TEXT"],
            "idle body order"
        );
        let (tx, rx) = std::sync::mpsc::channel();
        let mut idle = crate::services::claude::herdr_turn::HerdrTurnLines::default();
        for line in tail.lines() {
            assert!(idle.process_for_test(line, &tx));
        }
        let herdr_bodies: Vec<_> = rx
            .try_iter()
            .filter_map(|message| match message {
                StreamMessage::Text { content } => Some(content),
                _ => None,
            })
            .collect();
        assert_eq!(
            herdr_bodies,
            ["BRANCH_THOUGHT", "BRANCH_TEXT"],
            "native Herdr body order"
        );
        assert_eq!(
            crate::services::discord::recovery_engine::extract_response_from_output_pub(
                f.pane.path.to_str().unwrap(),
                branch_start
            ),
            "BRANCH_THOUGHTBRANCH_TEXT",
            "recovery body order"
        );
        for _body in std::iter::once(response).chain(idle_bodies) {
            let sent = claim_then_send(
                Some(BodyClaim::new(
                    f.pane.channel.get(),
                    Some(RuntimeHandoffKind::ClaudeTui),
                )),
                || async { panic!("a second relay must not publish an O-owned body") },
            )
            .await;
            assert!(matches!(sent, Ok(BodySend::<()>::OwnedByO)));
        }
        drop(recovered);
        let mut restarted = f.engine();
        restarted.capture().unwrap();
        restarted.deliver(20).await;
        assert_eq!(
            f.posts(),
            ["A_BODY", "OLD_BRANCH", "BRANCH_TEXT"],
            "restart and both relay paths must leave each body posted once"
        );
    });
}
fn novel(f: &Fixture, body: &str) -> String {
    record(&f.pane.b, "n1", "2026-10-01T03:00:00Z", body, false)
}
fn boundary(f: &Fixture) -> Boundary {
    f.channel()
        .rotation()
        .unwrap()
        .link(&f.b())
        .unwrap()
        .boundary
        .clone()
}
fn pending(f: &Fixture) {
    assert!(matches!(boundary(f), Boundary::Pending { .. }));
}
fn opened(f: &Fixture, from: u64) {
    let mut store = f.channel();
    let rotation = store.rotation().unwrap();
    let link = rotation.link(&f.b()).unwrap();
    assert_eq!(link.boundary, Boundary::Owed { from });
    assert_eq!(link.parent, Some(f.a()));
    assert!(
        store.ledger().boundary_evidence_for_test(&f.b()).is_some(),
        "resolution must survive reopening"
    );
    assert!(store.apply_resolved_boundaries().unwrap().is_empty());
}
async fn until(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(15), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("state did not converge");
}

#[test]
fn running_host_discovers_unknown_b_during_a_post_and_posts_each_piece_once() {
    run(async |f| {
        std::fs::write(&f.pane.path, "").unwrap();
        let _selected = crate::services::tui_o::cutover::test_override::force_candidates(&[(
            f.pane.channel.get(),
            RuntimeHandoffKind::ClaudeTui,
        )]);
        f.gate.acquired();
        let ready = Arc::new(Readiness::default());
        let hosts = host::start(ShadowProvider::Claude, true, || HostParts {
            io: f.io.clone(),
            runtime_root: Some(f.root.clone()),
            gate: f.gate.clone(),
            readiness: ready.clone(),
        });
        until(|| ready.is_ready(f.pane.channel.get())).await;
        f.mock
            .hold_next_note
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let a = record(&f.pane.a, "a1", "2026-10-01T01:00:00Z", "A_BODY", false);
        std::fs::write(&f.pane.path, &a).unwrap();
        let held = tokio::time::timeout(Duration::from_secs(15), f.mock.note_held.notified()).await;
        assert!(
            held.is_ok(),
            "A POST must begin: alarms={:?}, posts={:?}, cursor={:?}",
            f.io.base.alarms.0.lock().unwrap(),
            f.posts(),
            f.channel().cursor(&f.a())
        );
        let before = f.channel().cursor(&f.a()).cloned();
        let b = format!("{}{}", prefix(&f), novel(&f, "N_BODY"));
        f.publish_provisional(&b);
        assert_eq!(f.channel().cursor(&f.a()).cloned(), before);
        f.mock.release_held_note.notify_one();
        until(|| f.posts() == ["A_BODY", "N_BODY"]).await;
        until(|| {
            use crate::services::tui_o::shadow::{UnitKey, UnitKind};
            use crate::services::tui_o::store::ledger::PieceOutcome;
            let key = UnitKey {
                channel_id: f.pane.channel.get(),
                provider: ShadowProvider::Claude,
                native_key: "n1:0".into(),
                kind: UnitKind::Body,
            };
            f.channel()
                .ledger()
                .latest_piece(&key, 0)
                .is_some_and(|(_, p)| matches!(p.outcome, Some(PieceOutcome::Posted(_))))
        })
        .await;
        assert!(ready.is_ready(f.pane.channel.get()));
        assert!(hosts.iter().all(|task| !task.is_finished()));
        opened(&f, prefix(&f).len() as u64);
        assert_eq!(
            f.channel().cursor(&f.a()).cloned(),
            before,
            "B cannot reset A cursor/hash"
        );
        f.assert_posted("A", &a);
        f.assert_posted("B", &b);
        assert_eq!(
            crate::services::discord::inflight::load_inflight_state_read_only(
                &crate::services::provider::ProviderKind::Claude,
                f.pane.channel.get()
            )
            .unwrap()
            .output_path,
            f.pane.row().output_path
        );
        assert!(
            !f.io
                .base
                .alarms
                .0
                .lock()
                .unwrap()
                .iter()
                .any(|(_, a)| matches!(
                    a,
                    crate::services::tui_o::writer::WriterAlarm::TooManyReaders { .. }
                        | crate::services::tui_o::writer::WriterAlarm::Halted { .. }
                ))
        );
        for task in hosts {
            task.abort();
            let _ = task.await;
        }
        let mut e = f.engine();
        e.capture().unwrap();
        e.deliver(100).await;
        assert_eq!(f.posts(), ["A_BODY", "N_BODY"]);
        f.assert_posted("N", &novel(&f, "N_BODY"));
    });
}

#[test]
fn a_tail_written_during_held_post_remains_owed_after_b_discovery() {
    run(async |f| {
        f.initialize(0);
        f.gate.acquired();
        let mut e = f.engine();
        e.capture().unwrap();
        f.mock
            .hold_next_note
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let delivery = tokio::spawn(async move {
            e.deliver(1).await;
            e
        });
        tokio::time::timeout(Duration::from_secs(15), f.mock.note_held.notified())
            .await
            .expect("A POST must begin");
        let before = f.channel().cursor(&f.a()).cloned();
        let tail = record(&f.pane.a, "a2", "2026-10-01T01:30:00Z", "A_TAIL", false);
        append(&f.pane.path, &tail);
        let b = format!("{}{}", prefix(&f), novel(&f, "N_BODY"));
        f.publish_provisional(&b);
        assert_eq!(f.channel().cursor(&f.a()).cloned(), before);
        f.mock.release_held_note.notify_one();
        let mut e = delivery.await.unwrap();
        e.capture().unwrap();
        e.deliver(100).await;
        assert_eq!(f.posts(), ["A_BODY", "A_TAIL", "N_BODY"]);
        f.assert_posted("A tail", &tail);
        f.assert_posted("B", &b);
        drop(e);
        let mut e = f.engine();
        e.capture().unwrap();
        e.deliver(100).await;
        assert_eq!(f.posts(), ["A_BODY", "A_TAIL", "N_BODY"]);
    });
}

#[test]
fn multipart_anchor_needs_every_piece_posted() {
    use crate::services::tui_o::store::ledger::LedgerEntry;
    use crate::services::tui_o::writer::pieces::Derived;
    run(async |f| {
        let text = "anchor ".repeat(800);
        let a = record(&f.pane.a, "a1", "2026-10-01T01:00:00Z", &text, false);
        std::fs::write(&f.pane.path, &a).unwrap();
        f.initialize(0);
        let mut e = f.engine();
        e.capture().unwrap();
        let pieces: Vec<_> = e
            .owed
            .iter()
            .filter_map(|d| match d {
                Derived::Piece(p) => Some(p.clone()),
                _ => None,
            })
            .collect();
        assert!(pieces.len() > 1);
        for (i, p) in pieces.iter().enumerate().take(pieces.len() - 1) {
            e.writer
                .store()
                .append_ledger(LedgerEntry::Prepared {
                    tool_card_members: Vec::new(),
                    reply_to: None,
                    notice_origin: None,
                    serial: i as u64,
                    unit_key: p.unit_key.clone(),
                    piece_index: p.index,
                    payload: p.payload.clone(),
                    anchor_id: 100 + i as u64,
                    epoch: 1,
                    nonce: None,
                    local_retry: None,
                })
                .unwrap();
            e.writer
                .store()
                .append_ledger(LedgerEntry::Posted {
                    serial: i as u64,
                    msg_id: 101 + i as u64,
                    tool_card_members: Vec::new(),
                    confirmation: None,
                    settled_coord: None,
                })
                .unwrap();
        }
        let p = record(&f.pane.b, "a1", "2026-10-01T02:00:00Z", &text, false);
        f.publish_provisional(&format!("{p}{}", novel(&f, "N_BODY")));
        e.capture().unwrap();
        pending(&f);
        let last = pieces.last().unwrap();
        let serial = (pieces.len() - 1) as u64;
        e.writer
            .store()
            .append_ledger(LedgerEntry::Prepared {
                tool_card_members: Vec::new(),
                reply_to: None,
                notice_origin: None,
                serial,
                unit_key: last.unit_key.clone(),
                piece_index: last.index,
                payload: last.payload.clone(),
                anchor_id: 100 + serial,
                epoch: 1,
                nonce: None,
                local_retry: None,
            })
            .unwrap();
        e.writer
            .store()
            .append_ledger(LedgerEntry::Posted {
                serial,
                msg_id: 101 + serial,
                tool_card_members: Vec::new(),
                confirmation: None,
                settled_coord: None,
            })
            .unwrap();
        e.capture().unwrap();
        opened(&f, p.len() as u64);
        f.gate.acquired();
        e.deliver(100).await;
        assert_eq!(f.posts(), ["N_BODY"]);
        f.assert_posted("N", &novel(&f, "N_BODY"));
    });
}
