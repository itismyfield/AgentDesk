use super::*;
use std::cell::Cell;

thread_local! {
    static PARSES: Cell<usize> = const { Cell::new(0) };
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
    writer.append(path, &event(seq), false, None).unwrap();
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
    let result = writer.append(&path, &event(2), false, None);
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
fn judgments_fold_once_per_log_and_replay_the_prefix_before_filtering() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("7572.log");
    let mut writer = Writer::default();
    let source = source_id(Some("session-1"), "one.jsonl", (1, 1));
    let claude = |seq| BindingEvent {
        provider: "claude".into(),
        execution_nonce: Some("execution".into()),
        ..event(seq)
    };
    let mut pin = claude(1);
    pin.new = BindingTarget::Source(source.clone());
    let mut prompt = claude(3);
    prompt.old = Some(source.clone());
    prompt.new = BindingTarget::Source(source);
    prompt.evidence.hook_event = Some("user_prompt_submit".into());
    for row in [&pin, &claude(2), &prompt] {
        let published = DateTime::from_timestamp(row.seq as i64, 0);
        writer.append(&path, row, true, published).unwrap();
    }
    let refolded = Cell::new(false);
    let judge = |after| claude_fold::judged_since_at(&path, after, || refolded.set(true));
    let suffix = [(prompt, true)];
    assert_eq!(judge(2).unwrap(), suffix);
    assert!(refolded.replace(false));
    for _ in 0..19 {
        assert_eq!(judge(2).unwrap(), suffix);
    }
    assert_eq!(judge(0).unwrap().len(), 3);
    assert!(!refolded.get(), "warm cache must not fold the log again");
    let next = claude(4);
    writer.append(&path, &next, false, None).unwrap();
    assert_eq!(judge(3).unwrap(), [(next, false)]);
    assert!(refolded.replace(false), "append must refresh the judgment");

    let before = fs::metadata(&path).unwrap();
    let replacement = path.with_extension("replacement");
    let rewritten = fs::read_to_string(&path)
        .unwrap()
        .replace("session-2", "session-1")
        .replace("\"seq\":1", "\"seq\":9");
    fs::write(&replacement, rewritten).unwrap();
    assert_eq!(fs::metadata(&replacement).unwrap().len(), before.len());
    let mtime = if cfg!(unix) {
        filetime::FileTime::from_last_modification_time(&before)
    } else {
        filetime::FileTime::from_unix_time(1, 0)
    };
    filetime::set_file_mtime(&replacement, mtime).unwrap();
    fs::rename(&replacement, &path).unwrap();
    let changed = judge(2).unwrap();
    assert!(
        refolded.replace(false),
        "replacement must refresh the judgment"
    );
    assert_eq!(
        changed
            .iter()
            .map(|(e, flag)| (e.seq, *flag))
            .collect::<Vec<_>>(),
        [(9, false), (3, false), (4, false)]
    );

    APPEND_FAULT.set(Some("sync"));
    let result = writer.append(&path, &event(5), false, None);
    APPEND_FAULT.set(None);
    assert!(result.is_err());
    filetime::set_file_mtime(&path, mtime).unwrap();
    assert_eq!(judge(2).unwrap(), changed);
    refolded.set(false);

    fs::write(&path, b"{invalid}\n").unwrap();
    let error = judge(u64::MAX).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("1 unreadable binding event line")
    );
    assert!(!refolded.get(), "invalid input must not reach the fold");
}

#[test]
fn strict_read_parses_a_log_again_only_when_its_bytes_change() {
    let dir = tempfile::tempdir().unwrap();
    set_test_root(Some(dir.path()));
    let path = log_path(7572).unwrap();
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
