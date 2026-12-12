use super::*;
use std::cell::Cell;
use std::sync::Arc;

thread_local! {
    static PARSES: Cell<usize> = const { Cell::new(0) };
    static CLONES: Cell<usize> = const { Cell::new(0) };
}

struct Counted(BindingEvent);

impl Clone for Counted {
    fn clone(&self) -> Self {
        CLONES.with(|count| count.set(count.get() + 1));
        Self(self.0.clone())
    }
}

impl<'de> Deserialize<'de> for Counted {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        PARSES.with(|count| count.set(count.get() + 1));
        BindingEvent::deserialize(deserializer).map(Self)
    }
}

fn event(seq: u64) -> BindingEvent {
    BindingEvent {
        seq,
        channel_id: 7572,
        provider: "codex".into(),
        tmux_session: "cache-fixture".into(),
        execution_nonce: None,
        old: None,
        new: BindingTarget::Pending {
            payload_session_id: format!("session-{seq}"),
            payload_transcript_path: None,
        },
        cause: BindingCause::Startup,
        parent_hint: None,
        evidence: BindingEvidence {
            hook_event: None,
            received_at: Utc::now(),
        },
        committed_at: Utc::now(),
    }
}

fn append(writer: &mut Writer, path: &Path, seq: u64) {
    writer.append(path, &event(seq), false, None, None).unwrap();
}

#[test]
fn failed_append_invalidates_even_when_rollback_restores_file_stamp() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("7572.log");
    let mut writer = Writer::default();
    append(&mut writer, &path, 1);
    read_log::<Counted>(&path).unwrap();
    let before = fs::metadata(&path).unwrap();
    APPEND_FAULT.with(|fault| fault.set(Some("sync")));
    let result = writer.append(&path, &event(2), false, None, None);
    APPEND_FAULT.with(|fault| fault.set(None));
    assert!(result.is_err());
    assert_eq!(fs::metadata(&path).unwrap().len(), before.len());
    filetime::set_file_mtime(
        &path,
        filetime::FileTime::from_last_modification_time(&before),
    )
    .unwrap();
    PARSES.with(|count| count.set(0));
    assert_eq!(read_log::<Counted>(&path).unwrap().records.len(), 1);
    assert_eq!(
        PARSES.with(Cell::get),
        1,
        "every write attempt invalidates cached reads"
    );
    read_log::<Counted>(&path).unwrap();
    assert_eq!(
        PARSES.with(Cell::get),
        1,
        "an unchanged log is not parsed again"
    );
}

#[test]
fn repeated_reads_of_an_unchanged_log_neither_parse_nor_copy_it() {
    let dir = tempfile::tempdir().unwrap();
    set_test_root(Some(dir.path()));
    let path = log_path(7572).unwrap().unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut writer = Writer::default();
    (1..=3).for_each(|seq| append(&mut writer, &path, seq));
    let judged = binding_events_judged_since(7572, 0).unwrap();
    let shared = read_log::<Logged>(&path).unwrap();
    let before = fs::metadata(&path).unwrap();
    let bytes = fs::read_to_string(&path).unwrap();
    fs::write(&path, bytes.replace("session-2", "session-9")).unwrap();
    let mtime = filetime::FileTime::from_last_modification_time(&before);
    filetime::set_file_mtime(&path, mtime).unwrap();
    let on_disk = parse_log::<Logged>(&path).unwrap();
    assert_ne!(on_disk.records[1].event, judged[1].0, "the file changed");
    PARSES.with(|count| count.set(0));
    CLONES.with(|count| count.set(0));
    for _ in 0..20 {
        assert_eq!(read_log::<Counted>(&path).unwrap().records.len(), 3);
        assert_eq!(binding_events_judged_since(7572, 0).unwrap(), judged);
        assert!(Arc::ptr_eq(&read_log::<Logged>(&path).unwrap(), &shared));
    }
    assert_eq!(Arc::strong_count(&shared), 2, "judgments hold no copy");
    assert_eq!(PARSES.with(Cell::get), 3, "one parse of 3 rows");
    assert_eq!(CLONES.with(Cell::get), 0, "shared, not copied");
    append(&mut writer, &path, 4);
    let grown = binding_events_judged_since(7572, 0).unwrap();
    assert_eq!(grown[1].0, on_disk.records[1].event);
    assert_eq!(
        grown.iter().map(|(e, _)| e.seq).collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    set_test_root(None);
}

#[test]
fn strict_read_parses_a_log_again_only_when_its_bytes_change() {
    let dir = tempfile::tempdir().unwrap();
    set_test_root(Some(dir.path()));
    let path = log_path(7572).unwrap().unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut writer = Writer::default();
    append(&mut writer, &path, 1);
    let builds = || crate::utils::parsed_bytes::BUILDS.with(Cell::get);
    let seqs = || {
        let read = records_strict(7572).unwrap();
        read.map(|records| records.iter().map(|r| r.seq).collect::<Vec<_>>())
    };
    let start = builds();
    for _ in 0..5 {
        assert_eq!(seqs(), Ok(vec![1]));
    }
    assert_eq!(builds() - start, 1, "an unchanged log is parsed once");

    append(&mut writer, &path, 2);
    assert_eq!(seqs(), Ok(vec![1, 2]), "the writer's own append");
    let published = fs::read(&path).unwrap();

    let before = fs::metadata(&path).unwrap();
    let rewritten = String::from_utf8(published.clone()).unwrap();
    fs::write(&path, rewritten.replace("\"seq\":2", "\"seq\":9")).unwrap();
    filetime::set_file_mtime(
        &path,
        filetime::FileTime::from_last_modification_time(&before),
    )
    .unwrap();
    assert_eq!(fs::metadata(&path).unwrap().len(), before.len());
    let gap = CorruptKind::SeqGap {
        expected: 2,
        found: 9,
    };
    assert_eq!(
        seqs(),
        Err(Corrupt { line: 2, kind: gap }),
        "in-place rewrite"
    );

    let replacement = path.with_extension("replacement");
    fs::write(&replacement, &published).unwrap();
    fs::rename(&replacement, &path).unwrap();
    assert_eq!(seqs(), Ok(vec![1, 2]), "a replaced log");

    forget_channel_for_tests(7572);
    let start = builds();
    assert_eq!(seqs(), Ok(vec![1, 2]));
    assert_eq!(builds() - start, 1, "a restart parses the log again");
    set_test_root(None);
}
