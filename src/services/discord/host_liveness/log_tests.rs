use super::local_tmux;
use crate::services::tmux_common::session_temp_path;

fn probe_logs(run: impl FnOnce(&str, &str)) -> Vec<String> {
    crate::logging::test_capture::pin_callsite_interest();
    let root = crate::config::TestRuntimeRootGuard::new();
    let name = root.path().file_name().unwrap().to_str().unwrap();
    let marker = session_temp_path(name, "host_kind");
    let output = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .without_time()
        .with_writer(std::sync::Mutex::new(output.reopen().unwrap()))
        .finish();
    tracing::subscriber::with_default(subscriber, || run(name, &marker));
    std::fs::read_to_string(output.path())
        .unwrap()
        .lines()
        .filter(|line| line.contains("tmux probe "))
        .map(str::to_owned)
        .collect()
}

fn levels(lines: &[String]) -> Vec<&str> {
    lines
        .iter()
        .map(|line| line.split_whitespace().next().unwrap())
        .collect()
}

#[test]
fn unchanged_deferred_probes_log_first_at_info_and_repeats_at_debug() {
    let lines = probe_logs(|name, marker| {
        std::fs::write(marker, "herdr").unwrap();
        for _ in 0..4 {
            assert!(!local_tmux(name, None));
        }
    });
    assert_eq!(
        levels(&lines),
        ["INFO", "DEBUG", "DEBUG", "DEBUG"],
        "{lines:?}"
    );
}

#[test]
fn deferred_probe_logs_changed_evidence_and_recovery_at_info() {
    let lines = probe_logs(|name, marker| {
        for (kind, admitted) in [
            ("herdr", false),
            ("process", false),
            ("tmux", true),
            ("tmux", true),
            ("process", false),
        ] {
            std::fs::write(marker, kind).unwrap();
            assert_eq!(local_tmux(name, None), admitted);
        }
    });
    assert_eq!(
        levels(&lines),
        ["INFO", "INFO", "INFO", "INFO"],
        "{lines:?}"
    );
    assert!(lines[1].contains("Known(Process)"), "{lines:?}");
    assert!(lines[2].contains("tmux probe resumed"), "{lines:?}");
    assert!(lines[3].contains("tmux probe deferred"), "{lines:?}");
}

#[test]
fn deferred_probe_logs_an_absent_row_separately() {
    let lines = probe_logs(|name, marker| {
        std::fs::write(marker, "herdr").unwrap();
        assert!(!local_tmux(name, None));
    });
    assert_eq!(levels(&lines), ["INFO"], "{lines:?}");
    assert!(lines[0].contains("row_present=false"), "{lines:?}");
    assert!(!lines[0].contains("row_tmux="), "{lines:?}");
}
