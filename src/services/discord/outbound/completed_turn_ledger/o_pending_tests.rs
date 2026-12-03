use super::*;
use crate::services::discord::outbound::o_delivery_evidence::tests::{
    Alarms, Fixture, Lease, bounded,
};
use crate::services::tui_o::{
    ownership::OwnershipGate,
    shadow::{CaptureOutcome, CaptureSource, capture::SourceCapture},
    store::{
        OStore,
        spool::{SpoolFrame, source_key},
    },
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
    let (mut fixture, work) = spooled_rows(channel, rows).await;
    for item in work {
        assert_eq!(
            bounded("thinking delivery", fixture.writer.deliver(&item)).await,
            Step::Done
        );
    }
    fixture
}

async fn spooled_rows(
    channel: u64,
    rows: Vec<(serde_json::Value, serde_json::Value, [u32; 2])>,
) -> (Fixture, Vec<Derived>) {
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
    let mut capture = SourceCapture::open(fixture.source.clone(), fixture.row.last_offset).unwrap();
    fixture.writer.store().set_segment_max_for_tests(1);
    set_spool_version(&fixture, 0, rows[0].2[0]);
    let mut owed = Vec::new();
    let last = rows.len() - 1;
    for (index, (source_row, derived, [first_version, rest_version])) in
        rows.into_iter().enumerate()
    {
        writeln!(file, "{source_row}").unwrap();
        if index == last {
            writeln!(file, "{terminal}").unwrap();
        }
        let CaptureOutcome::Batch(batch) = capture.poll(1024 * 1024) else {
            panic!("capture")
        };
        fixture
            .writer
            .store()
            .append_spool(&batch, &capture.prefix_hash())
            .unwrap();
        set_spool_version(&fixture, fixture.row.last_offset, first_version);
        fixture.row.last_offset = batch.captured_through;
        let mut record = batch.records.into_iter().next().unwrap();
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
        owed.extend(work);
    }
    (fixture, owed)
}

fn set_spool_version(fixture: &Fixture, offset: u64, version: u32) {
    if version == 10 {
        return;
    }
    let key = source_key(&fixture.source);
    let spool = fixture
        .root
        .join("o_store")
        .join(fixture.row.channel_id.to_string())
        .join("spool")
        .join(format!("{key}-{offset:020}.seg"));
    let bytes = std::fs::read(&spool).unwrap();
    let newline = bytes.iter().position(|byte| *byte == b'\n').unwrap();
    let mut header: serde_json::Value = serde_json::from_slice(&bytes[..newline]).unwrap();
    header["identity_version"] = json!(version);
    let mut rewritten = serde_json::to_vec(&header).unwrap();
    rewritten.extend_from_slice(&bytes[newline..]);
    std::fs::write(spool, rewritten).unwrap();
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
    let deadline = Instant::now() + std::time::Duration::from_secs(2);
    let plan = terminal(&fixture, deadline);
    assert_eq!(plan.body, thought);
    assert_eq!(plan.version, 8);
    assert_eq!(plan.pieces[0].payload, posted[0]);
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
async fn boundary_manifest_proves_only_the_selected_turn_layout() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let thought = boundary_thought();
    assert_eq!(thought.encode_utf16().count(), 2003);

    for (channel, versions, expected) in [
        (854909, [8, 8], 8),
        (854910, [9, 9], 9),
        (854911, [10, 10], 10),
        (854912, [8, 10], 8),
    ] {
        let fixture = recorded_thinking(channel, &thought, true, versions).await;
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        let plan = terminal(&fixture, deadline);
        assert_eq!(plan.version, expected);
        assert_eq!(plan.body, thought);
        assert_eq!(plan.pieces.len(), 2);
        assert_eq!(plan.pieces[0].payload.starts_with(LABEL), expected == 10);

        {
            let posted = fixture.port.messages.lock().unwrap();
            assert_eq!(posted.len(), 2);
            for (index, version) in versions.into_iter().enumerate() {
                assert_eq!(
                    posted[index].content == plan.pieces[index].payload,
                    version == expected,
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
            versions == [expected; 2],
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
    // A v8 record selects the old layout for the whole turn, including the v10 block.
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
    for (channel, rows, settles) in [
        (854915, single(&grows), true),
        (854916, single(&unmapped), true),
        (
            854917,
            vec![(v8.clone(), v8, [8, 8]), (v10.clone(), v10, [10, 10])],
            false,
        ),
        (854918, shrinks.to_vec(), true),
    ] {
        let fixture = recorded_rows(channel, rows).await;
        let posted = fixture.port.messages.lock().unwrap().len();
        assert_eq!(posted, 256, "channel {channel}");

        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let plan = terminal(&fixture, deadline);
        assert_eq!(
            bounded(
                "v8 receipts past the v10 piece cap",
                o_delivery_evidence::episode(&fixture.root, None, &*fixture.port, &plan, deadline),
            )
            .await
            .is_some(),
            settles,
            "channel {channel}",
        );
        assert_eq!(fixture.port.messages.lock().unwrap().len(), posted);
    }
}

#[tokio::test]
async fn v10_at_key_cap_settles_with_local_and_runner_receipts_pg() {
    use crate::dispatch::test_support::DispatchPostgresTestDb;
    use crate::services::discord::krx_tui_o_test_host::repost_probe::{Fake, run};
    use crate::services::tui_o::{
        repost::{
            io::{RepostHttp, probe::matcher::ObservedMessage},
            o_piece_delivery::{self, ReceiptOutcome},
            runner::{ChannelTurn, Runner, Tick},
        },
        store::ledger::PieceOutcome,
    };
    use std::sync::atomic::Ordering::SeqCst;

    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let provider = ProviderKind::Claude;
    let text = (0..254)
        .map(|index| format!("{index:03}{}", "x".repeat(1977)))
        .collect::<Vec<_>>()
        .join("\n");
    let row = thinking_row("fenced", &shrinking_fenced_thought(), Some(&text));
    let db = bounded(
        "create receipt database",
        DispatchPostgresTestDb::create("o_shared_cap", "O mixed receipts at the local key cap"),
    )
    .await;
    let pool = bounded("migrate receipt database", db.connect_and_migrate()).await;
    for (channel, loses_response) in [(854919, true), (854920, false)] {
        let (mut fixture, work) =
            spooled_rows(channel, vec![(row.clone(), row.clone(), [10, 10])]).await;
        assert_eq!(work.len(), 256);
        let scope = run("o_shared_cap");
        if loses_response {
            let turn = ChannelTurn::<RepostHttp>::new(
                Runner::new(pool.clone(), 42, scope.clone()),
                Box::new(|| None),
                channel,
                fixture.root.join("repost-provenance.jsonl"),
            );
            fixture.writer = fixture.writer.with_repost(Some(Box::new(turn)));
        }
        for (index, item) in work.iter().enumerate() {
            if loses_response && index == 255 {
                fixture.port.uncertain.store(1, SeqCst);
            }
            assert_eq!(
                bounded("v10 writer delivery", fixture.writer.deliver(item)).await,
                Step::Done
            );
        }
        let ledger = fixture.writer.store().ledger();
        assert_eq!(ledger.next_serial(), 256);
        for serial in 0..256 {
            let outcome = &ledger.piece(serial).unwrap().outcome;
            if loses_response && serial == 255 {
                assert!(matches!(outcome, Some(PieceOutcome::Unresolved(_))));
            } else {
                assert!(matches!(outcome, Some(PieceOutcome::Posted(_))));
            }
        }

        let (http, _guard) = bounded("pending manifest Discord fixture", fixture.http()).await;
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
        let shared = if loses_response {
            assert!(read_ledger(&provider, channel).is_none());
            assert_eq!(read(&pending_path).unwrap().len(), 1);
            fixture.port.uncertain.store(0, SeqCst);
            bounded(
                "admit uncertain original",
                fixture.writer.repost_turn_for_test(),
            )
            .await;
            let admitted = bounded(
                "read admissions",
                o_piece_delivery::admitted_keys(&pool, channel),
            )
            .await
            .unwrap();
            assert_eq!(admitted.len(), 1);
            let messages = fixture.port.messages.lock().unwrap().clone();
            let reader = Fake::with(messages.iter().map(|message| ObservedMessage {
                id: message.id,
                channel_id: channel,
                author_id: message.author_id,
                content: message.content.clone(),
                rich_embeds: 0,
                footers: Vec::new(),
                nonce: None,
            }));
            let mut runner = Runner::new(pool.clone(), 42, scope);
            let Tick::Ran(report) = bounded(
                "recover Discord receipt",
                runner.tick_for_test(
                    channel,
                    &reader,
                    &[messages[254].id],
                    Instant::now() - std::time::Duration::from_secs(60),
                ),
            )
            .await
            .unwrap();
            assert_eq!(report.recorded.len(), 1);
            assert_eq!(report.recorded[0].0, messages[255].id);
            assert!(matches!(
                report.recorded[0].1,
                ReceiptOutcome::Recorded { .. }
            ));
            let shared = crate::services::discord::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
            bounded(
                "project with runner receipt",
                project(&shared, &provider, channel),
            )
            .await;
            shared
        } else {
            local
        };
        let ledger =
            read_ledger(&provider, channel).expect("v10 receipts should settle the pending input");
        assert!(ledger.settled_ids().contains(&fixture.row.user_msg_id));
        assert!(read(&pending_path).unwrap().is_empty());
        let plan = fixture.plan();
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        assert!(
            bounded(
                "prove v10 terminal tail",
                o_delivery_evidence::tail(
                    &http,
                    &shared,
                    o_delivery_evidence::Frame {
                        provider: &provider,
                        channel: serenity::ChannelId::new(channel),
                        path: &fixture.source.path,
                        file: (fixture.source.dev, fixture.source.ino),
                        range: plan.range,
                        body: &plan.body,
                        sent: 0,
                    },
                    deadline,
                )
            )
            .await
            .is_some()
        );
        assert_eq!(fixture.port.messages.lock().unwrap().len(), 256);
        assert_eq!(fixture.sends.load(SeqCst), 0);
    }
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
    let fixture = recorded_thinking(854907, "short thought", true, [10, 10]).await;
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
    manifest.as_object_mut().unwrap().remove("single_layout");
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

async fn persist_boundary_manifest(fixture: &Fixture, version: u32) -> PathBuf {
    let provider = ProviderKind::Claude;
    let channel = fixture.row.channel_id;
    let _o = cutover::test_override::force_channels(&[(
        channel,
        crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    )]);
    bounded("capture pending manifest", capture(&provider, &fixture.row)).await;
    let pending_path = path(&provider, channel).unwrap();
    let mut stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&pending_path).unwrap()).unwrap();
    let old = &mut stored[0]["manifest"];
    old.as_object_mut().unwrap().remove("single_layout");
    old["version"] = json!(version);
    let thought = boundary_thought();
    let (pieces, labelled) =
        crate::services::tui_o::shadow::unit_plan::split_thinking(&thought, version);
    assert!(!labelled);
    assert_eq!(pieces.len(), 2);
    assert_eq!(pieces[0].1, 1994);
    let body_ends = [
        pieces[0].0.strip_suffix("\n```").unwrap().len() + 1,
        thought.len(),
    ];
    for (index, ((payload, _), body_end)) in pieces.into_iter().zip(body_ends).enumerate() {
        let piece = &mut old["pieces"][index];
        piece["payload"] = json!(payload);
        piece["body_end"] = json!(body_end);
        piece.as_object_mut().unwrap().remove("thinking_label");
    }
    std::fs::write(&pending_path, serde_json::to_vec(&stored).unwrap()).unwrap();
    pending_path
}

#[tokio::test]
async fn persisted_v8_and_v9_boundary_manifests_settle_with_v10_receipts() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let row = thinking_row("thought", &boundary_thought(), None);
    let provider = ProviderKind::Claude;
    for (channel, version) in [(854913, 8), (854914, 9)] {
        let (mut fixture, work) =
            spooled_rows(channel, vec![(row.clone(), row.clone(), [10, 10])]).await;
        let pending_path = persist_boundary_manifest(&fixture, version).await;
        let (_http, _guard) = bounded("pending manifest Discord fixture", fixture.http()).await;
        let shared = crate::services::discord::make_shared_data_for_tests();
        let before = std::fs::read(&pending_path).unwrap();
        bounded(
            "project before writer delivery",
            project(&shared, &provider, channel),
        )
        .await;
        assert!(
            std::fs::read(&pending_path).unwrap() == before,
            "unproved v{version} context changed"
        );
        assert!(read_ledger(&provider, channel).is_none());

        for item in work {
            assert_eq!(
                bounded("thinking delivery", fixture.writer.deliver(&item)).await,
                Step::Done
            );
        }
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

#[tokio::test]
async fn persisted_v9_boundary_manifest_survives_spool_gc() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let provider = ProviderKind::Claude;
    let mut outcomes = Vec::new();
    for (channel, published_version) in [(854921, 9), (854922, 10)] {
        let mut fixture =
            recorded_thinking(channel, &boundary_thought(), true, [published_version; 2]).await;
        let pending_path = persist_boundary_manifest(&fixture, 9).await;
        let before = std::fs::read(&pending_path).unwrap();
        let store = fixture.writer.store();
        assert_eq!(store.retained_segments(&fixture.source), 2);
        for _ in 0..2 {
            store.gc_oldest_segment(&fixture.source).unwrap();
        }
        assert_eq!(store.retained_segments(&fixture.source), 0);
        let (_http, _guard) = bounded("pending manifest Discord fixture", fixture.http()).await;
        let shared = crate::services::discord::make_shared_data_for_tests();
        bounded(
            "project after spool GC",
            project(&shared, &provider, channel),
        )
        .await;

        let settled = read_ledger(&provider, channel)
            .is_some_and(|ledger| ledger.settled_ids().contains(&fixture.row.user_msg_id));
        let retained = std::fs::read(&pending_path).unwrap() == before;
        let cleared = read(&pending_path).unwrap().is_empty();
        outcomes.push((published_version, settled, cleared, retained));
        assert_eq!(fixture.sends.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(fixture.port.messages.lock().unwrap().len(), 2);
    }
    assert_eq!(outcomes, [(9, true, true, false), (10, false, false, true)]);
}
