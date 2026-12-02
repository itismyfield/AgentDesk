use super::*;
use crate::services::discord::outbound::o_delivery_evidence::tests::{
    Alarms, Fixture, Lease, bounded,
};
use crate::services::tui_o::{
    ownership::OwnershipGate,
    shadow::{CaptureOutcome, CaptureSource, capture::SourceCapture},
    store::{OStore, spool::SpoolFrame},
    writer::{
        deliver::{ChannelWriter, Step},
        pieces::{Derived, UnitDeriver},
    },
};
use serde_json::json;
use std::io::Write;

fn pending(id: u64, nonce: &str) -> Pending {
    Pending {
        version: 1,
        id,
        nonce: nonce.into(),
        session: None,
        path: None,
        file: None,
        start: None,
        input: "input".into(),
        body: "body".into(),
        captured_ms: now_epoch_ms(),
        manifest: None,
    }
}

#[test]
fn i7441b_delayed_projection_keeps_latest_queue_time_and_cap_order() {
    let mut ledger = CompletedTurnLedger::default();
    insert(&mut ledger, &pending(1, "B"), 1000);
    insert(&mut ledger, &pending(1, "A"), 100);
    assert_eq!(ledger.settled_commit_ms().get(&1), Some(&1000));
    insert(&mut ledger, &pending(1, "B"), 90);
    assert_eq!(ledger.settled_commit_ms().get(&1), Some(&1000));
    for id in 2..502 {
        insert(&mut ledger, &pending(id, "other"), 200 + id);
    }
    prune_ledger(&mut ledger, 1000);
    assert_eq!(ledger.entries.len(), LEDGER_ENTRY_CAP);
    assert_eq!(ledger.settled_commit_ms().get(&1), Some(&1000));
    assert!(
        !ledger
            .entries
            .iter()
            .any(|entry| entry.user_msg_id == 1 && entry.turn_nonce.as_deref() == Some("A"))
    );
}

#[tokio::test]
async fn i7441b_unresolved_context_stays_pending_without_completion() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let f = super::super::super::o_delivery_evidence::tests::Fixture::new(
        744105,
        ProviderKind::Claude,
        &["body"],
    )
    .await;
    let (_http, _http_guard) = f.http().await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let _o = crate::services::tui_o::cutover::test_override::force_channels(&[(
        f.row.channel_id,
        crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    )]);
    capture(&ProviderKind::Claude, &f.row).await;
    let pending_path = path(&ProviderKind::Claude, f.row.channel_id).unwrap();
    let before = std::fs::read(&pending_path).unwrap();
    f.port.messages.lock().unwrap().clear();
    project(&shared, &ProviderKind::Claude, f.row.channel_id).await;
    assert_eq!(std::fs::read(&pending_path).unwrap(), before);
    assert!(read_ledger(&ProviderKind::Claude, f.row.channel_id).is_none());
}

#[tokio::test]
async fn i7441b_fixed_manifest_projection_does_not_reread_past_source() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let f = super::super::super::o_delivery_evidence::tests::Fixture::new(
        744106,
        ProviderKind::Claude,
        &["body"],
    )
    .await;
    let (_http, _http_guard) = f.http().await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let _o = crate::services::tui_o::cutover::test_override::force_channels(&[(
        f.row.channel_id,
        crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    )]);
    capture(&ProviderKind::Claude, &f.row).await;
    std::fs::remove_file(&f.source.path).unwrap();
    manifest::SOURCE_BYTES.store(0, std::sync::atomic::Ordering::Relaxed);
    project(&shared, &ProviderKind::Claude, f.row.channel_id).await;
    assert_eq!(
        manifest::SOURCE_BYTES.load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert!(
        read_ledger(&ProviderKind::Claude, f.row.channel_id)
            .unwrap()
            .settled_ids()
            .contains(&f.row.user_msg_id)
    );
    assert!(
        read(&path(&ProviderKind::Claude, f.row.channel_id).unwrap())
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn i7441b_pending_recheck_and_failed_ledger_publication_preserve_context() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let f = super::super::super::o_delivery_evidence::tests::Fixture::new(
        744182,
        ProviderKind::Claude,
        &["body"],
    )
    .await;
    let (_http, _guard) = f.http().await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let _o = crate::services::tui_o::cutover::test_override::force_channels(&[(
        f.row.channel_id,
        crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    )]);
    capture(&ProviderKind::Claude, &f.row).await;
    let pending_path = path(&ProviderKind::Claude, f.row.channel_id).unwrap();
    let mut replacement = read(&pending_path).unwrap();
    replacement[0].nonce = "new captured context".into();
    let changed = pending_path.clone();
    *f.port.on_get.lock().unwrap() = Some(Box::new(move || {
        save(&changed, &replacement).unwrap();
    }));
    project(&shared, &ProviderKind::Claude, f.row.channel_id).await;
    assert!(read_ledger(&ProviderKind::Claude, f.row.channel_id).is_none());
    assert_eq!(
        read(&pending_path).unwrap()[0].nonce,
        "new captured context"
    );
    let ledger = ledger_path(&ProviderKind::Claude, f.row.channel_id).unwrap();
    std::fs::create_dir_all(&ledger).unwrap();
    let before = std::fs::read(&pending_path).unwrap();
    project(&shared, &ProviderKind::Claude, f.row.channel_id).await;
    assert_eq!(
        std::fs::read(&pending_path).unwrap(),
        before,
        "failed publication cannot release context"
    );
    std::fs::remove_dir(&ledger).unwrap();
    project(&shared, &ProviderKind::Claude, f.row.channel_id).await;
    let bytes = std::fs::read(&ledger).unwrap();
    assert!(read(&pending_path).unwrap().is_empty());
    project(&shared, &ProviderKind::Claude, f.row.channel_id).await;
    assert_eq!(std::fs::read(&ledger).unwrap(), bytes);
}

#[tokio::test]
async fn i7441b_capture_never_invents_old_nonce_or_non_input_completion() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let f = super::super::super::o_delivery_evidence::tests::Fixture::new(
        744189,
        ProviderKind::Claude,
        &["body"],
    )
    .await;
    let _o = crate::services::tui_o::cutover::test_override::force_channels(&[(
        f.row.channel_id,
        crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    )]);
    for variant in 0..4 {
        let mut row = f.row.clone();
        match variant {
            0 => row.turn_nonce = None,
            1 => row.user_msg_id = 0,
            2 => row.silent_turn = true,
            _ => {
                row.tui_terminal_kind =
                    Some(crate::services::agent_protocol::NativeTerminalKind::Aborted)
            }
        }
        capture(&ProviderKind::Claude, &row).await;
        assert!(
            !path(&ProviderKind::Claude, f.row.channel_id)
                .unwrap()
                .exists(),
            "invalid input {variant}"
        );
    }
    let file = path(&ProviderKind::Claude, f.row.channel_id).unwrap();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let old = pending(1, "old");
    save(&file, std::slice::from_ref(&old)).unwrap();
    let before = std::fs::read(&file).unwrap();
    let mut oversized = old;
    oversized.body = "x".repeat(8 * 1024 * 1024);
    assert!(save(&file, &[oversized]).is_none());
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

#[test]
fn i7441b_projection_preserves_nonmonotonic_a_append_order() {
    let mut ledger = CompletedTurnLedger {
        entries: vec![
            CompletedTurnEntry {
                user_msg_id: 1,
                turn_nonce: Some("old".into()),
                committed_at_epoch_ms: 1000,
            },
            CompletedTurnEntry {
                user_msg_id: 1,
                turn_nonce: Some("new".into()),
                committed_at_epoch_ms: 900,
            },
        ],
        ..Default::default()
    };
    assert_eq!(ledger.settled_commit_ms().get(&1), Some(&900));
    insert(&mut ledger, &pending(2, "B"), 950);
    assert_eq!(ledger.settled_commit_ms().get(&1), Some(&900));
    insert(&mut ledger, &pending(1, "old"), 1100);
    assert_eq!(ledger.settled_commit_ms().get(&1), Some(&900));
}

#[tokio::test]
async fn i7441b_pending_byte_eviction_and_corrupt_quarantine() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let f = super::super::super::o_delivery_evidence::tests::Fixture::new(
        744201,
        ProviderKind::Claude,
        &["body"],
    )
    .await;
    let _o = crate::services::tui_o::cutover::test_override::force_channels(&[(
        f.row.channel_id,
        crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    )]);
    let file = path(&ProviderKind::Claude, f.row.channel_id).unwrap();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let mut old = pending(1, "old");
    old.body = "x".repeat(4 * 1024 * 1024);
    let mut recent = pending(2, "recent");
    recent.body = "x".repeat(3 * 1024 * 1024);
    save(&file, &[old, recent]).unwrap();
    let mut row = f.row.clone();
    row.full_response = "x".repeat(2 * 1024 * 1024);
    capture(&ProviderKind::Claude, &row).await;
    let records = read(&file).unwrap();
    assert!(!records.iter().any(|p| p.id == 1));
    assert!(records.iter().any(|p| p.id == 2));
    assert!(records.iter().any(|p| p.id == row.user_msg_id));
    assert!(std::fs::metadata(&file).unwrap().len() <= 8 * 1024 * 1024);
    std::fs::write(&file, b"corrupt pending").unwrap();
    capture(&ProviderKind::Claude, &f.row).await;
    assert_eq!(read(&file).unwrap().len(), 1);
    let quarantined: Vec<_> = std::fs::read_dir(file.parent().unwrap())
        .unwrap()
        .flatten()
        .filter(|p| p.file_name().to_string_lossy().contains(".corrupt-"))
        .collect();
    assert_eq!(quarantined.len(), 1);
    assert_eq!(
        std::fs::read(quarantined[0].path()).unwrap(),
        b"corrupt pending"
    );
}

/// A reboot renumbers the transcript volume after capture left no manifest: the entry still names
/// that file by path and inode, so projection settles it; a new inode at the path stays pending.
#[cfg(unix)]
#[tokio::test]
async fn renumbered_source_projects_but_a_replaced_one_stays_pending() {
    use crate::services::tui_o::shadow::capture::renumber;
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let f = super::super::super::o_delivery_evidence::tests::Fixture::new(
        744771,
        ProviderKind::Claude,
        &["body"],
    )
    .await;
    let (_http, _http_guard) = f.http().await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let _o = crate::services::tui_o::cutover::test_override::force_channels(&[(
        f.row.channel_id,
        crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    )]);
    capture(&ProviderKind::Claude, &f.row).await;
    let pending_path = path(&ProviderKind::Claude, f.row.channel_id).unwrap();
    let mut captured = read(&pending_path).unwrap();
    assert!(captured[0].manifest.take().is_some());
    save(&pending_path, &captured).unwrap();
    let before = std::fs::read(&pending_path).unwrap();
    let aside = f.source.path.with_extension("aside");

    std::fs::rename(&f.source.path, &aside).unwrap();
    std::fs::copy(&aside, &f.source.path).unwrap();
    project(&shared, &ProviderKind::Claude, f.row.channel_id).await;
    assert_eq!(std::fs::read(&pending_path).unwrap(), before, "a new inode");
    assert!(read_ledger(&ProviderKind::Claude, f.row.channel_id).is_none());
    std::fs::rename(&aside, &f.source.path).unwrap();

    let _reboot = renumber::shift(&f.source.path, 1 << 40);
    project(&shared, &ProviderKind::Claude, f.row.channel_id).await;
    let ledger = read_ledger(&ProviderKind::Claude, f.row.channel_id).unwrap();
    assert!(ledger.settled_ids().contains(&f.row.user_msg_id));
    assert!(read(&pending_path).unwrap().is_empty());
}

/// A turn captured after a reboot records the renumbered dev while the O store keeps the old one;
/// projection still finds that stored source by path and inode and settles the entry.
#[cfg(unix)]
#[tokio::test]
async fn capture_after_a_reboot_projects_against_the_older_stored_source() {
    use crate::services::tui_o::shadow::capture::{file_identity, renumber};
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let mut f = super::super::super::o_delivery_evidence::tests::Fixture::new(
        744772,
        ProviderKind::Claude,
        &["body"],
    )
    .await;
    let (_http, _http_guard) = f.http().await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let _o = crate::services::tui_o::cutover::test_override::force_channels(&[(
        f.row.channel_id,
        crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    )]);
    let _reboot = renumber::shift(&f.source.path, 1 << 40);
    let live = file_identity(&std::fs::metadata(&f.source.path).unwrap());
    assert_ne!(live.0, f.source.dev);
    f.row.tui_terminal_source_file_identity = Some(live);
    capture(&ProviderKind::Claude, &f.row).await;
    let pending_path = path(&ProviderKind::Claude, f.row.channel_id).unwrap();
    let mut captured = read(&pending_path).unwrap();
    assert_eq!(captured[0].file, Some(live));
    captured[0].manifest = None;
    save(&pending_path, &captured).unwrap();

    project(&shared, &ProviderKind::Claude, f.row.channel_id).await;
    let ledger = read_ledger(&ProviderKind::Claude, f.row.channel_id).unwrap();
    assert!(ledger.settled_ids().contains(&f.row.user_msg_id));
    assert!(read(&pending_path).unwrap().is_empty());
}

const LABEL: &str = "-# 💭 생각\n";

fn boundary_thought() -> String {
    format!("```{}\n{}\n```", "a".repeat(1987), "b".repeat(8))
}

async fn recorded_v8_thinking(channel: u64, thought: &str, source_is_thinking: bool) -> Fixture {
    recorded_thinking(channel, thought, source_is_thinking, [8, 8]).await
}

async fn recorded_thinking(
    channel: u64,
    thought: &str,
    source_is_thinking: bool,
    versions: [u32; 2],
) -> Fixture {
    let thinking = thinking_row("thought", thought, None);
    let mut source_row = thinking.clone();
    if !source_is_thinking {
        source_row["message"]["content"][0] =
            json!({"type":"text","text":format!("{LABEL}{thought}")});
    }
    recorded_rows(channel, vec![(source_row, thinking, versions)]).await
}

fn thinking_row(id: &str, thought: &str, text: Option<&str>) -> serde_json::Value {
    let mut row = json!({"type":"assistant","uuid":id,"apiBlockIndex":0,
        "message":{"id":id,"content":[{"type":"thinking","thinking":thought}]}});
    if let Some(text) = text {
        row["message"]["content"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"text","text":text}));
    }
    row
}

/// Each row is (source line, line the writer derives from, [first piece version, rest version]).
async fn recorded_rows(
    channel: u64,
    rows: Vec<(serde_json::Value, serde_json::Value, [u32; 2])>,
) -> Fixture {
    let mut fixture = bounded(
        "thinking fixture",
        Fixture::new_with_terminal(
            channel,
            ProviderKind::Claude,
            &[],
            0,
            Some(json!({"type":"system","subtype":"metadata"})),
        ),
    )
    .await;
    let terminal = json!({"type":"result","result":""});
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&fixture.source.path)
        .unwrap();
    for (source_row, _, _) in &rows {
        writeln!(file, "{source_row}").unwrap();
    }
    writeln!(file, "{terminal}").unwrap();
    drop(file);
    let mut capture = SourceCapture::open(fixture.source.clone(), fixture.row.last_offset).unwrap();
    let CaptureOutcome::Batch(batch) = capture.poll(1024 * 1024) else {
        panic!("capture")
    };
    fixture
        .writer
        .store()
        .append_spool(&batch, &capture.prefix_hash())
        .unwrap();
    fixture.row.last_offset = batch.captured_through;
    for (mut record, (_, derived, [first_version, rest_version])) in
        batch.records.iter().cloned().zip(rows)
    {
        record.line = serde_json::to_vec(&derived).unwrap();
        let derive = |version| {
            UnitDeriver::new(channel, manifest::provider(&ProviderKind::Claude).unwrap())
                .derive_with_version(&record, version)
        };
        let mut work = derive(first_version);
        if rest_version != first_version {
            work.truncate(1);
            work.extend(derive(rest_version).into_iter().skip(1));
        }
        for item in work {
            assert_eq!(
                bounded("thinking delivery", fixture.writer.deliver(&item)).await,
                Step::Done
            );
        }
    }
    fixture
}

fn terminal(fixture: &Fixture, deadline: Instant) -> Manifest {
    let plan = manifest::build_terminal(
        &fixture.root,
        manifest::Query {
            provider: &ProviderKind::Claude,
            channel: fixture.row.channel_id,
            path: &fixture.source.path,
            file: (fixture.source.dev, fixture.source.ino),
            range: (0, fixture.row.last_offset),
        },
        deadline,
    )
    .unwrap();
    assert!(plan.completed);
    assert_eq!(plan.input.as_deref(), Some("input"));
    plan
}

#[tokio::test]
async fn v9_terminal_proves_v8_thinking_receipts_and_replays_without_posting_again() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let thought = format!("{}\r\nsecond row", "a".repeat(2100));
    let fixture = recorded_v8_thinking(854903, &thought, true).await;
    let channel = fixture.row.channel_id;
    let posted: Vec<_> = fixture
        .port
        .messages
        .lock()
        .unwrap()
        .iter()
        .map(|message| message.content.clone())
        .collect();
    assert_eq!(posted.len(), 2);
    assert_eq!(posted.concat(), thought);
    let spool = fixture
        .root
        .join("o_store")
        .join(channel.to_string())
        .join("spool");
    for entry in std::fs::read_dir(spool).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|extension| extension.to_str()) == Some("seg") {
            let bytes = std::fs::read(&path).unwrap();
            let newline = bytes.iter().position(|byte| *byte == b'\n').unwrap();
            let mut header: serde_json::Value = serde_json::from_slice(&bytes[..newline]).unwrap();
            header["identity_version"] = json!(8);
            let mut v8 = serde_json::to_vec(&header).unwrap();
            v8.extend_from_slice(&bytes[newline..]);
            std::fs::write(path, v8).unwrap();
        }
    }
    let deadline = Instant::now() + std::time::Duration::from_secs(2);
    let plan = terminal(&fixture, deadline);
    assert_eq!(plan.body, thought);
    assert_eq!(plan.pieces[0].payload, format!("{LABEL}{}", posted[0]));
    assert_eq!(plan.pieces[1].payload, posted[1]);
    assert!(
        bounded(
            "v8 thinking receipt",
            o_delivery_evidence::episode(&fixture.root, None, &*fixture.port, &plan, deadline),
        )
        .await
        .is_some()
    );

    drop(fixture.writer);
    let store = OStore::existing(&fixture.root).unwrap();
    let mut opened = store
        .open_channel(&store.read_era().unwrap().unwrap(), channel)
        .unwrap()
        .unwrap();
    let mut deriver = UnitDeriver::new(channel, manifest::provider(&ProviderKind::Claude).unwrap());
    let mut replayed = Vec::new();
    opened
        .for_each_frame(&fixture.source, |frame, version| {
            assert_eq!(version, 8);
            if let SpoolFrame::Record(record) = frame {
                replayed.extend(deriver.derive_with_version(&record, version));
            }
        })
        .unwrap();
    let gate = Arc::new(OwnershipGate::default());
    gate.acquired();
    let mut writer = ChannelWriter::new(opened, gate, fixture.port.clone(), Lease, Alarms);
    assert_eq!(replayed.len(), posted.len());
    for (work, originally_posted) in replayed.iter().zip(&posted) {
        let Derived::Piece(piece) = work else {
            panic!("expected replayed piece")
        };
        assert_eq!(&piece.payload, originally_posted);
        assert_eq!(
            bounded("v8 thinking replay", writer.deliver(work)).await,
            Step::Done
        );
    }
    assert_eq!(fixture.port.messages.lock().unwrap().len(), posted.len());
}

#[tokio::test]
async fn v10_boundary_manifest_proves_only_complete_thinking_layouts() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let thought = boundary_thought();
    assert_eq!(thought.encode_utf16().count(), 2003);

    for (channel, versions) in [
        (854909, [8, 8]),
        (854910, [9, 9]),
        (854911, [10, 10]),
        (854912, [8, 10]),
    ] {
        let fixture = recorded_thinking(channel, &thought, true, versions).await;
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        let plan = terminal(&fixture, deadline);
        assert_eq!(plan.version, 10);
        assert_eq!(plan.body, thought);
        assert_eq!(plan.pieces.len(), 2);
        assert!(plan.pieces[0].payload.starts_with(LABEL));

        {
            let posted = fixture.port.messages.lock().unwrap();
            assert_eq!(posted.len(), 2);
            for (index, version) in versions.into_iter().enumerate() {
                assert_eq!(
                    posted[index].content == plan.pieces[index].payload,
                    version == 10,
                    "piece {index}, versions {versions:?}",
                );
            }
        }

        assert_eq!(
            bounded(
                "boundary thinking receipt",
                o_delivery_evidence::episode(&fixture.root, None, &*fixture.port, &plan, deadline),
            )
            .await
            .is_some(),
            versions[0] == versions[1],
            "versions {versions:?}",
        );
        assert_eq!(fixture.port.messages.lock().unwrap().len(), 2);
    }
}

fn shrinking_fenced_thought() -> String {
    // v8 splits after the opener (3 pieces), and v10 before it (2 pieces).
    format!(
        "{}\n```{}\n{}\n ```",
        "a".repeat(1970),
        "q".repeat(14),
        "b".repeat(1967)
    )
}

#[tokio::test]
async fn v8_receipts_stay_provable_when_the_v10_layout_exceeds_the_piece_cap() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    // v8 splits the thought at the newline at 1988 (2 pieces); v10's smaller first piece moves
    // that split back to the opener (3 pieces). With 254 text pieces: 256 vs 257.
    let grows = format!("```\n{}\n{}\n```", "a".repeat(1984), "b".repeat(8));
    // v10's third piece takes the real closing fence as its synthetic one; its fourth maps nothing.
    let unmapped = format!("```\n{}\n{}\n```", "a".repeat(1984), "b".repeat(1979));
    let text = |pieces| vec!["x".repeat(1980); pieces].join("\n");
    let single = |thought: &str| {
        let row = thinking_row("thought", thought, Some(&text(254)));
        vec![(row.clone(), row, [8, 8])]
    };
    // A v10 receipt for another block stays provable while only the growing block falls back.
    let v8 = thinking_row("thought", &grows, None);
    let v10 = thinking_row("thought-b", &boundary_thought(), Some(&text(252)));
    let fenced = shrinking_fenced_thought();
    let rows = [
        ("f", fenced.as_str(), None),
        ("g", &grows, None),
        ("h", &grows, Some(text(249))),
    ];
    let shrinks = rows.map(|(id, thought, text)| {
        let row = thinking_row(id, thought, text.as_deref());
        (row.clone(), row, [8, 8])
    });
    for (channel, rows) in [
        (854915, single(&grows)),
        (854916, single(&unmapped)),
        (
            854917,
            vec![(v8.clone(), v8, [8, 8]), (v10.clone(), v10, [10, 10])],
        ),
        (854918, shrinks.to_vec()),
    ] {
        let fixture = recorded_rows(channel, rows).await;
        let posted = fixture.port.messages.lock().unwrap().len();
        assert_eq!(posted, 256, "channel {channel}");

        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let plan = terminal(&fixture, deadline);
        assert!(
            bounded(
                "v8 receipts past the v10 piece cap",
                o_delivery_evidence::episode(&fixture.root, None, &*fixture.port, &plan, deadline),
            )
            .await
            .is_some(),
            "channel {channel}",
        );
        assert_eq!(fixture.port.messages.lock().unwrap().len(), posted);
    }
}

#[tokio::test]
async fn v10_overflowing_local_lookup_settles_from_shared_receipts_pg() {
    use crate::dispatch::test_support::DispatchPostgresTestDb;
    use crate::services::tui_o::{
        repost::{
            identity::IDENTITY_VERSION,
            o_piece_delivery::{self as receipts, NewDelivery, PieceKey, Receipt, ReceiptMethod},
        },
        store::ledger::PieceOutcome,
    };

    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let channel = 854919;
    let provider = ProviderKind::Claude;
    let text = (0..254)
        .map(|index| format!("{index:03}{}", "x".repeat(1977)))
        .collect::<Vec<_>>()
        .join("\n");
    let row = thinking_row("fenced", &shrinking_fenced_thought(), Some(&text));
    let mut fixture = recorded_rows(channel, vec![(row.clone(), row, [10, 10])]).await;
    assert_eq!(fixture.port.messages.lock().unwrap().len(), 256);
    let (_http, _guard) = bounded("pending manifest Discord fixture", fixture.http()).await;
    let _o =
        cutover::test_override::force_channels(&[(channel, fixture.row.runtime_kind.unwrap())]);
    bounded("capture pending input", capture(&provider, &fixture.row)).await;
    let pending_path = path(&provider, channel).unwrap();
    let local = crate::services::discord::make_shared_data_for_tests();
    bounded(
        "project with local evidence",
        project(&local, &provider, channel),
    )
    .await;
    assert!(read_ledger(&provider, channel).is_none());
    assert_eq!(read(&pending_path).unwrap().len(), 1);

    let db = bounded(
        "create receipt database",
        DispatchPostgresTestDb::create("o_shared_cap", "O shared receipts past local cap"),
    )
    .await;
    let pool = bounded("migrate receipt database", db.connect_and_migrate()).await;
    // Seed the receipts visible after recovery, using the writer's keys and posted message IDs.
    let ledger = fixture.writer.store().ledger();
    bounded("record shared receipts", async {
        for serial in 0..ledger.next_serial() {
            let piece = ledger.piece(serial).unwrap();
            let Some(PieceOutcome::Posted(id)) = piece.outcome else {
                panic!("writer did not post piece {serial}");
            };
            let key = PieceKey::new(piece.unit_key.clone(), piece.piece_index).unwrap();
            receipts::admit(
                &pool,
                &NewDelivery::uncertain_for_test(
                    key.clone(),
                    piece.payload.clone(),
                    IDENTITY_VERSION,
                    piece.anchor_id,
                    42,
                    serial,
                    "fixture".into(),
                ),
            )
            .await
            .unwrap();
            receipts::record_receipt(
                &pool,
                &Receipt::for_test(key, id, 42, None, ReceiptMethod::ExactMatch),
            )
            .await
            .unwrap();
        }
    })
    .await;

    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    bounded(
        "project with shared receipts",
        project(&shared, &provider, channel),
    )
    .await;
    let ledger =
        read_ledger(&provider, channel).expect("shared receipts should settle the pending input");
    assert!(ledger.settled_ids().contains(&fixture.row.user_msg_id));
    assert!(read(&pending_path).unwrap().is_empty());
    assert_eq!(fixture.sends.load(std::sync::atomic::Ordering::SeqCst), 0);
    bounded("close receipt pool", pool.close()).await;
    bounded("drop receipt database", db.drop()).await;
}

#[tokio::test]
async fn labelled_text_does_not_accept_an_unlabelled_thinking_receipt_for_its_key() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let fixture = recorded_v8_thinking(854904, "visible prose", false).await;
    assert_eq!(
        fixture.port.messages.lock().unwrap()[0].content,
        "visible prose"
    );
    let deadline = Instant::now() + std::time::Duration::from_secs(2);
    let plan = terminal(&fixture, deadline);
    assert_eq!(plan.body, format!("{LABEL}visible prose"));
    assert_eq!(plan.pieces[0].payload, plan.body);
    assert!(
        bounded(
            "labelled prose receipt",
            o_delivery_evidence::episode(&fixture.root, None, &*fixture.port, &plan, deadline),
        )
        .await
        .is_none()
    );
}

#[tokio::test]
async fn thinking_label_piece_is_readable_by_older_and_newer_manifests() {
    #[derive(serde::Deserialize)]
    struct PieceBeforeLabel {
        index: u32,
        payload: String,
        body_end: usize,
    }
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let fixture = recorded_v8_thinking(854907, "short thought", true).await;
    let plan = terminal(&fixture, Instant::now() + std::time::Duration::from_secs(2));
    let piece = &plan.pieces[0];
    assert!(piece.thinking_label);

    let mut stored = serde_json::to_value(&plan).unwrap();
    let older: PieceBeforeLabel = serde_json::from_value(stored["pieces"][0].clone()).unwrap();
    assert_eq!(
        (older.index, older.payload, older.body_end),
        (piece.index, piece.payload.clone(), piece.body_end)
    );

    let fields = stored["pieces"][0].as_object_mut().unwrap();
    assert!(fields.remove("thinking_label").is_some());
    let newer: Manifest = serde_json::from_value(stored).unwrap();
    assert!(!newer.pieces[0].thinking_label);
    assert_eq!(newer.pieces[0].payload, piece.payload);
    assert_eq!(newer.pieces[0].body_end, piece.body_end);
}

#[tokio::test]
async fn persisted_v8_pending_manifest_settles_after_v9_upgrade() {
    const THOUGHT: &str = "short thought";
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let fixture = recorded_v8_thinking(854908, THOUGHT, true).await;
    let channel = fixture.row.channel_id;
    let provider = ProviderKind::Claude;
    let (_http, _guard) = bounded("pending manifest Discord fixture", fixture.http()).await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let _o = cutover::test_override::force_channels(&[(
        channel,
        crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    )]);
    bounded("capture pending manifest", capture(&provider, &fixture.row)).await;
    let pending_path = path(&provider, channel).unwrap();
    let mut stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&pending_path).unwrap()).unwrap();
    let manifest = &mut stored[0]["manifest"];
    assert!(
        manifest["pieces"][0]
            .as_object_mut()
            .unwrap()
            .remove("thinking_label")
            .is_some()
    );
    std::fs::remove_file(&fixture.source.path).unwrap();
    let receipt = fixture.port.messages.lock().unwrap()[0].clone();
    assert_eq!(receipt.content, THOUGHT);
    let posted_ms = u64::try_from(
        serenity::MessageId::new(receipt.id)
            .created_at()
            .timestamp_millis(),
    )
    .unwrap();

    for (version, payload, settles) in [
        (7, THOUGHT, false),
        (8, "other thought", false),
        (8, THOUGHT, true),
    ] {
        let manifest = &mut stored[0]["manifest"];
        manifest["version"] = json!(version);
        manifest["body"] = json!(payload);
        manifest["pieces"][0]["payload"] = json!(payload);
        manifest["pieces"][0]["body_end"] = json!(payload.len());
        std::fs::write(&pending_path, serde_json::to_vec(&stored).unwrap()).unwrap();
        let pending = read(&pending_path).unwrap();
        assert_eq!(pending.len(), 1);
        bounded(
            "project persisted manifest",
            project(&shared, &provider, channel),
        )
        .await;
        let ledger = read_ledger(&provider, channel);
        if settles {
            let ledger = ledger.unwrap();
            assert_eq!(ledger.entries.len(), 1);
            let entry = &ledger.entries[0];
            assert_eq!(entry.user_msg_id, fixture.row.user_msg_id);
            assert_eq!(entry.turn_nonce, fixture.row.turn_nonce);
            assert_eq!(entry.committed_at_epoch_ms, posted_ms);
            assert!(read(&pending_path).unwrap().is_empty());
        } else {
            assert!(ledger.is_none(), "version {version}, payload {payload}");
            assert!(read(&pending_path).unwrap() == pending);
        }
        assert_eq!(fixture.sends.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(fixture.port.messages.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn persisted_v8_and_v9_boundary_manifests_settle_with_v10_receipts() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let thought = boundary_thought();
    let provider = ProviderKind::Claude;
    for (channel, version) in [(854913, 8), (854914, 9)] {
        let fixture = recorded_thinking(channel, &thought, true, [10, 10]).await;
        let (_http, _guard) = bounded("pending manifest Discord fixture", fixture.http()).await;
        let shared = crate::services::discord::make_shared_data_for_tests();
        let _o = cutover::test_override::force_channels(&[(
            channel,
            crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
        )]);
        bounded("capture pending manifest", capture(&provider, &fixture.row)).await;

        let pending_path = path(&provider, channel).unwrap();
        let mut stored = read(&pending_path).unwrap();
        assert_eq!(stored.len(), 1);
        let plan = stored[0].manifest.as_mut().unwrap();
        assert_eq!(plan.version, 10);
        assert!(plan.pieces[0].payload.starts_with(LABEL));
        plan.version = version;
        plan.pieces = std::mem::take(&mut plan.previous_thinking_pieces);
        assert_eq!(plan.pieces.len(), 2);
        assert_eq!(plan.pieces[0].payload.encode_utf16().count(), 1994);
        save(&pending_path, &stored).unwrap();

        bounded(
            "project persisted boundary manifest",
            project(&shared, &provider, channel),
        )
        .await;
        let ledger = read_ledger(&provider, channel).unwrap_or_else(|| {
            panic!("v{version} pending manifest did not settle from v10 receipts")
        });
        assert!(ledger.settled_ids().contains(&fixture.row.user_msg_id));
        assert!(read(&pending_path).unwrap().is_empty());
        assert_eq!(fixture.sends.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(fixture.port.messages.lock().unwrap().len(), 2);
    }
}
