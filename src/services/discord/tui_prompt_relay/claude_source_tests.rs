use super::*;

#[test]
fn timestamp_continuation_binding_supersedes_stale_launch_binding() {
    let tmp = tempfile::tempdir().unwrap();
    let launch_path = tmp.path().join("old.jsonl");
    let continuation_path = tmp.path().join("new.jsonl");
    std::fs::write(
        &launch_path,
        concat!(
            "{\"timestamp\":\"2026-07-10T00:00:01Z\"}\n",
            "{\"timestamp\":\"2026-07-10T00:00:09Z\"}\n"
        ),
    )
    .unwrap();
    std::fs::write(
        &continuation_path,
        concat!(
            "{\"timestamp\":\"2026-07-10T00:00:10Z\"}\n",
            "{\"timestamp\":\"2026-07-10T00:00:11Z\"}\n"
        ),
    )
    .unwrap();
    filetime::set_file_mtime(
        &launch_path,
        filetime::FileTime::from_unix_time(1_700_000_000, 0),
    )
    .unwrap();
    filetime::set_file_mtime(
        &continuation_path,
        filetime::FileTime::from_unix_time(1_700_000_001, 0),
    )
    .unwrap();
    let binding =
        |path: &Path, session: &str| crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: path.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some(session.to_string()),
            last_offset: 0,
            relay_last_offset: None,
        };
    let existing = binding(&continuation_path, "new");
    let launch = binding(&launch_path, "old");
    assert!(claude_continuation_binding_supersedes_launch(
        &existing, &launch
    ));

    std::fs::write(
        &continuation_path,
        "{\"timestamp\":\"2026-07-10T00:00:08Z\"}\n",
    )
    .unwrap();
    assert!(!claude_continuation_binding_supersedes_launch(
        &existing, &launch
    ));
}
