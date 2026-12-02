use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::shadow::{IDENTITY_VERSION, ShadowProvider, SourceId};
use crate::services::tui_o::store::InitSource;
use crate::services::tui_o::writer::binding::{BindingCause, BindingTarget};
use crate::services::tui_o::writer::deliver::Step;
use crate::services::tui_o::writer::pieces::{Derived, UnitDeriver};
use crate::services::tui_o::writer::rotation::Sources;
use crate::services::tui_o::writer::test_support::{
    CHANNEL, FakeBindings, Harness, Writer, append, bound, ledger_path, row,
};
use serde_json::json;
use sha2::Digest;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

fn fixture(count: usize) -> (Harness, Vec<SourceId>, Arc<FakeBindings>) {
    let mut sources = Vec::new();
    let harness = Harness::build(|root| {
        (0..count)
            .map(|i| {
                let path = root.join(format!("{i}.jsonl"));
                std::fs::write(&path, b"").unwrap();
                let source_id = source_id_for(&format!("s{i}"), &path).unwrap();
                sources.push(source_id.clone());
                InitSource {
                    source_id,
                    delivery_start: 0,
                    prefix_hash: hex::encode(sha2::Sha256::digest(b"")),
                }
            })
            .collect()
    });
    harness.gate.acquired();
    let bindings = Arc::new(FakeBindings::new());
    bindings.commit(bound(
        1,
        None,
        BindingTarget::Source(sources[0].clone()),
        BindingCause::Startup,
        None,
    ));
    (harness, sources, bindings)
}

fn resume(
    harness: &Harness,
    bindings: Arc<FakeBindings>,
) -> (
    Sources<FakeBindings>,
    Writer,
    UnitDeriver,
    VecDeque<Derived>,
) {
    let mut writer = harness.writer();
    let mut sources = Sources::new(CHANNEL, ShadowProvider::Claude, bindings);
    let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
    let mut owed = VecDeque::new();
    sources
        .resume(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    sources.follow(&mut writer).unwrap();
    (sources, writer, deriver, owed)
}

fn codex(value: serde_json::Value) -> Vec<u8> {
    let mut line = serde_json::to_vec(&value).unwrap();
    line.push(b'\n');
    line
}

fn body(id: &str, text: &str) -> Vec<u8> {
    codex(json!({"type": "response_item", "payload": {
        "type": "message", "role": "assistant", "id": id,
        "content": [{"type": "output_text", "text": text}]}}))
}

fn turn_event(kind: &str, turn_id: &str) -> Vec<u8> {
    codex(json!({"type": "event_msg", "payload": {"type": kind, "turn_id": turn_id}}))
}

fn resume_codex(
    harness: &Harness,
    bindings: Arc<FakeBindings>,
) -> (
    Sources<FakeBindings>,
    Writer,
    UnitDeriver,
    VecDeque<Derived>,
) {
    let mut writer = harness.writer();
    let mut sources = Sources::new(CHANNEL, ShadowProvider::Codex, bindings);
    let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
    let mut owed = VecDeque::new();
    sources
        .resume(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    sources.follow(&mut writer).unwrap();
    (sources, writer, deriver, owed)
}

fn segments(harness: &Harness) -> Vec<PathBuf> {
    let dir = harness._runtime.path().join("o_store");
    let dir = dir.join(CHANNEL.to_string()).join("spool");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "seg"))
        .collect();
    paths.sort();
    paths
}

/// The segment header line's identity version, rewritten when `set` is given.
fn header_version(segment: &std::path::Path, set: Option<u32>) -> u64 {
    let bytes = std::fs::read(segment).unwrap();
    let split = bytes.iter().position(|byte| *byte == b'\n').unwrap();
    let mut header: serde_json::Value = serde_json::from_slice(&bytes[..split]).unwrap();
    if let Some(version) = set {
        header["identity_version"] = version.into();
        let mut rewritten = serde_json::to_vec(&header).unwrap();
        rewritten.extend_from_slice(&bytes[split..]);
        std::fs::write(segment, rewritten).unwrap();
    }
    header["identity_version"].as_u64().unwrap()
}

fn payloads(owed: &VecDeque<Derived>) -> Vec<String> {
    let pieces = owed.iter().filter_map(|item| match item {
        Derived::Piece(piece) => Some(piece.payload.clone()),
        _ => None,
    });
    pieces.collect()
}

#[tokio::test]
async fn a_v2_codex_spool_resumes_under_the_current_version_without_reposting_a_delivered_piece() {
    let (harness, ids, bindings) = fixture(1);
    let long = "중단 전 긴 본문".repeat(400);
    let turn = [
        turn_event("task_started", "t1"),
        body("a1", &long),
        body("a2", "pending body"),
        turn_event("turn_aborted", "t1"),
    ];
    append(&ids[0].path, &turn.concat());
    let (mut sources, mut writer, mut deriver, mut owed) = resume_codex(&harness, bindings.clone());
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    let expected = payloads(&owed);
    assert!(
        expected.len() >= 3,
        "exercise a split body and a pending body"
    );
    assert_eq!(writer.deliver(&owed.pop_front().unwrap()).await, Step::Done);
    let expected_owed = owed.clone();
    drop((sources, writer));
    let written = segments(&harness);
    for segment in &written {
        header_version(segment, Some(2));
    }
    let (mut sources, mut writer, mut deriver, mut owed) = resume_codex(&harness, bindings);
    assert_eq!(
        owed, expected_owed,
        "v2 frames retain every unposted piece with its exact key/index"
    );
    assert_eq!(sources.replayed.posted, 1);
    while let Some(item) = owed.pop_front() {
        assert_eq!(writer.deliver(&item).await, Step::Done);
    }
    assert_eq!(
        harness.port.posts(),
        expected,
        "each piece posts exactly once"
    );
    append(&ids[0].path, &turn_event("task_started", "t2"));
    append(&ids[0].path, &body("a3", "after the upgrade"));
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    while let Some(item) = owed.pop_front() {
        assert_eq!(writer.deliver(&item).await, Step::Done);
    }
    let posts = harness.port.posts();
    assert_eq!(posts[expected.len()..], ["after the upgrade"]);
    let rolled = segments(&harness);
    assert_eq!(rolled[..written.len()], written[..]);
    assert_eq!(rolled.len(), written.len() + 1);
    let current = header_version(rolled.last().unwrap(), None);
    assert_eq!(current, u64::from(IDENTITY_VERSION));
}
#[tokio::test]
async fn input_notice_upgrade_preserves_body_v2_through_v6_and_old_prepared_without_origin() {
    for version in 2..=6 {
        let (harness, ids, bindings) = fixture(1);
        append(
            &ids[0].path,
            &[row("old", "already delivered"), row("new", "owed body")].concat(),
        );
        let (mut sources, mut writer, mut deriver, mut owed) = resume(&harness, bindings.clone());
        sources
            .capture(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        let first = owed.pop_front().expect("positive old body capture");
        assert_eq!(writer.deliver(&first).await, Step::Done);
        assert_eq!(harness.port.posts(), ["already delivered"]);
        let expected = owed.clone();
        assert!(
            expected
                .iter()
                .any(|item| matches!(item, Derived::Piece(_)))
        );
        drop((sources, writer));
        for segment in segments(&harness) {
            header_version(&segment, Some(version));
        }
        let bytes = std::fs::read(ledger_path(&harness)).unwrap();
        assert!(!String::from_utf8(bytes).unwrap().contains("notice_origin"));
        let (_, mut writer, _, mut replayed) = resume(&harness, bindings);
        assert_eq!(
            writer.store().ledger().piece(0).unwrap().notice_origin,
            None
        );
        assert_eq!(
            replayed, expected,
            "Body identity/payload changed for v{version}"
        );
        while let Some(item) = replayed.pop_front() {
            assert_eq!(writer.deliver(&item).await, Step::Done);
        }
        assert_eq!(harness.port.posts(), ["already delivered", "owed body"]);
        assert!(
            !harness
                ._runtime
                .path()
                .join("o_store/input_notice.floor")
                .exists()
        );
    }
}
