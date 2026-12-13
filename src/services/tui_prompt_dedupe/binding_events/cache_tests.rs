use super::*;
use std::cell::Cell;

thread_local! {
    static PARSES: Cell<usize> = const { Cell::new(0) };
    static LOGGED_CLONES: Cell<usize> = const { Cell::new(0) };
}

impl Clone for Logged {
    fn clone(&self) -> Self {
        LOGGED_CLONES.with(|count| count.set(count.get() + 1));
        Self {
            event: self.event.clone(),
            codex_ownership: self.codex_ownership.clone(),
            ..*self
        }
    }
}

#[derive(Clone)]
struct Counted(BindingEvent);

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

#[cfg(target_os = "linux")]
fn thread_reads() -> (u64, u64, u64) {
    use std::io::Read;

    let mut buffer = [0; 1024];
    let mut file = fs::File::open("/proc/thread-self/io").unwrap();
    let len = file.read(&mut buffer).unwrap();
    assert!(len < buffer.len(), "thread I/O snapshot filled the buffer");
    let snapshot = std::str::from_utf8(&buffer[..len]).unwrap();
    let complete = snapshot
        .strip_suffix('\n')
        .expect("partial thread I/O line");
    let field = |prefix: &str| {
        complete
            .lines()
            .find_map(|line| line.strip_prefix(prefix))
            .unwrap_or_else(|| panic!("missing {prefix} in {snapshot}"))
            .parse::<u64>()
            .unwrap()
    };
    (field("syscr: "), field("rchar: "), len as u64)
}

#[cfg(target_os = "linux")]
fn measure_reads<T>(phase: &str, expected_chars: u64, run: impl FnOnce() -> T) -> T {
    let (calls, chars, snapshot_len) = thread_reads();
    let result = run();
    let (end_calls, end_chars, _) = thread_reads();
    let read_syscalls = end_calls
        .checked_sub(calls)
        .and_then(|delta| delta.checked_sub(1))
        .unwrap();
    let read_chars = end_chars
        .checked_sub(chars)
        .and_then(|delta| delta.checked_sub(snapshot_len))
        .unwrap();
    eprintln!("{phase} read_syscalls={read_syscalls} read_chars={read_chars}");
    assert_eq!(read_chars, expected_chars, "{phase}");
    if expected_chars == 0 {
        assert_eq!(read_syscalls, 0, "{phase}");
    } else {
        assert!(read_syscalls > 0, "{phase}");
    }
    result
}

#[cfg(target_os = "linux")]
#[test]
fn repeated_judgments_read_log_only_after_append() {
    const HITS: usize = 20;

    let dir = tempfile::tempdir().unwrap();
    let previous_root = test_root();
    set_test_root(Some(dir.path()));
    let path = log_path(7572).unwrap().unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut writer = Writer::default();
    let mut append_row = |seq| {
        let _logs = lock_logs();
        append(&mut writer, &path, seq);
    };
    for seq in 1..=3 {
        append_row(seq);
    }
    let bytes = fs::metadata(&path).unwrap().len();
    let judge = || binding_events_judged_since(7572, 0).unwrap();
    let seqs =
        |rows: &[(BindingEvent, bool)]| rows.iter().map(|(event, _)| event.seq).collect::<Vec<_>>();
    eprintln!("channel=7572 after_seq=0 R=3 N={HITS} B={bytes}");
    measure_reads("empty", 0, || ());
    {
        let _logs = lock_logs();
        let control = measure_reads("control", bytes, || fs::read(&path).unwrap());
        assert_eq!(control.len() as u64, bytes);
    }
    let first = measure_reads("first", bytes, judge);
    assert_eq!(seqs(&first), [1, 2, 3]);
    measure_reads("hits", 0, || {
        for _ in 0..HITS {
            assert_eq!(judge(), first);
        }
    });

    append_row(4);
    let grown_bytes = fs::metadata(&path).unwrap().len();
    assert!(grown_bytes > bytes);
    eprintln!("B4={grown_bytes}");
    let grown = measure_reads("after_append", grown_bytes, judge);
    assert_eq!(seqs(&grown), [1, 2, 3, 4]);
    assert_eq!(measure_reads("next_hit", 0, judge), grown);
    set_test_root(previous_root.as_deref());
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
    let judged = binding_judgments(7572).unwrap().unwrap();
    LOGGED_CLONES.with(|count| count.set(0));
    for _ in 0..20 {
        let repeated = binding_judgments(7572).unwrap().unwrap();
        assert!(std::sync::Arc::ptr_eq(&judged, &repeated));
        assert_eq!(
            repeated.since(2).map(|(e, _)| e.seq).collect::<Vec<_>>(),
            [3]
        );
    }
    assert_eq!(LOGGED_CLONES.with(Cell::get), 0, "no log row copied");
    append(&mut writer, &path, 4);
    let grown = binding_judgments(7572).unwrap().unwrap();
    assert!(!std::sync::Arc::ptr_eq(&judged, &grown));
    assert_eq!(
        grown.since(0).map(|(e, _)| e.seq).collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    #[cfg(unix)]
    {
        let before = fs::metadata(&path).unwrap();
        let bytes = fs::read_to_string(&path).unwrap();
        fs::write(&path, bytes.replace("session-2", "session-9")).unwrap();
        filetime::set_file_mtime(
            &path,
            filetime::FileTime::from_last_modification_time(&before),
        )
        .unwrap();
        let rewritten = binding_judgments(7572).unwrap().unwrap();
        assert!(!std::sync::Arc::ptr_eq(&grown, &rewritten));
        assert!(matches!(
            &rewritten.since(1).next().unwrap().0.new,
            BindingTarget::Pending { payload_session_id, .. } if payload_session_id == "session-9"
        ));
    }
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
