use super::*;
use std::cell::Cell;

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
    let path = log_path(7573).unwrap().unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut writer = Writer::default();
    for seq in 1..=3 {
        writer
            .append(
                &path,
                &BindingEvent {
                    channel_id: 7573,
                    ..event(seq)
                },
                false,
                None,
                None,
            )
            .unwrap();
    }
    let judged = binding_events_judged_since(7573, 0).unwrap();
    PARSES.with(|count| count.set(0));
    CLONES.with(|count| count.set(0));
    for _ in 0..20 {
        assert_eq!(read_log::<Counted>(&path).unwrap().records.len(), 3);
        assert_eq!(binding_events_judged_since(7573, 0).unwrap(), judged);
    }
    assert_eq!(PARSES.with(Cell::get), 3, "an unchanged log is parsed once");
    assert_eq!(
        CLONES.with(Cell::get),
        0,
        "an unchanged log is shared, not copied"
    );

    writer
        .append(
            &path,
            &BindingEvent {
                channel_id: 7573,
                ..event(4)
            },
            false,
            None,
            None,
        )
        .unwrap();
    let grown = binding_events_judged_since(7573, 3).unwrap();
    assert_eq!(
        grown.iter().map(|(e, _)| e.seq).collect::<Vec<_>>(),
        vec![4]
    );
    assert_eq!(read_log::<Counted>(&path).unwrap().records.len(), 4);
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
