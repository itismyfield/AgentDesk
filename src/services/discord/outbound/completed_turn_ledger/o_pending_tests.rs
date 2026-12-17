use super::*;
use crate::services::discord::outbound::o_delivery_evidence::tests::{Fixture, bounded};
use crate::services::tui_o::{
    shadow::{CaptureOutcome, CaptureSource, capture::SourceCapture},
    store::spool::source_key,
    writer::{
        deliver::Step,
        pieces::{Derived, UnitDeriver},
    },
};
use serde_json::json;
use std::io::Write;

fn pending(id: u64, nonce: &str) -> Pending {
    Pending {
        version: 1,
        id,
        source_ids: Vec::new(),
        origins: Vec::new(),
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
    row.input_origin_ids = vec!["B".into()];
    let mut conflicting = row.clone();
    conflicting.session_id = Some("different-session".into());
    assert!(capture(&ProviderKind::Claude, &row).await);
    let original = std::fs::read(&file).unwrap();
    assert!(!capture(&ProviderKind::Claude, &conflicting).await);
    assert!(std::fs::read(&file).unwrap() == original);
    let mut failures = Vec::new();
    for (boundary, size, evictable) in [
        ("age", 2, true),
        ("count", LEDGER_ENTRY_CAP, true),
        ("count", LEDGER_ENTRY_CAP, false),
        ("bytes", 2, true),
        ("bytes", 2, false),
    ] {
        let mut entries: Vec<_> = (1..=size as u64).map(|id| pending(id, "prior")).collect();
        for entry in &mut entries {
            entry.origins = vec![format!("A-{}", entry.id)];
            if boundary == "age" {
                entry.captured_ms -= LEDGER_RETENTION_MS + 1;
            }
        }
        if evictable {
            entries.last_mut().unwrap().origins.clear();
        }
        if boundary == "bytes" {
            entries[0].body = "a".repeat(4 * 1024 * 1024);
            entries[1].body = "b".repeat(3 * 1024 * 1024);
        }
        save(&file, &entries).unwrap();
        let before = std::fs::read(&file).unwrap();
        let accepted = capture(&ProviderKind::Claude, &row).await;
        let after = read(&file).unwrap();
        let intact = if evictable {
            after.len() == size
                && after[..size - 1] == entries[..size - 1]
                && after.last().unwrap().origins == row.input_origin_ids
        } else {
            std::fs::read(&file).unwrap() == before
        };
        if accepted != evictable || !intact {
            failures.push((boundary, evictable, accepted, intact));
        }
    }
    assert!(
        failures.is_empty(),
        "boundary, cache available, accepted, preserved: {failures:?}"
    );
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

fn boundary_thought() -> String {
    format!("```{}\n{}\n```", "a".repeat(1987), "b".repeat(8))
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
