//! Discord leaf tests (`codex_absence`, `runtime_store`, `session_transition`) that reach Discord
//! runtime items; each file stays beside the module it tests.

#[path = "../codex_absence/observation_tests.rs"]
mod codex_absence_observation;
#[path = "../codex_absence/replacement_tests.rs"]
mod codex_absence_replacement;
#[path = "../runtime_store/durable_publish_tests.rs"]
mod runtime_store_durable_publish;
#[path = "../session_transition_tests.rs"]
mod session_transition;

use super::local_tmux;
use crate::services::session_host::session_temp_path;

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
            ("retired-fixture-host", false),
            ("tmux", true),
            ("tmux", true),
            ("retired-fixture-host", false),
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
    assert!(
        lines[1].contains("Unrecognized") && lines[1].contains("retired-fixture-host"),
        "{lines:?}"
    );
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

#[test]
fn a_death_marker_is_new_evidence_for_a_deferred_probe() {
    let lines = probe_logs(|name, marker| {
        std::fs::write(marker, "herdr").unwrap();
        assert!(!local_tmux(name, None));
        assert!(!local_tmux(name, None));
        let dead_marker = crate::services::tmux_common::session_dead_marker_path(name);
        std::fs::write(dead_marker, "dead").unwrap();
        assert!(!local_tmux(name, None));
        assert!(!local_tmux(name, None));
    });
    assert_eq!(
        levels(&lines),
        ["INFO", "DEBUG", "INFO", "DEBUG"],
        "{lines:?}"
    );
    assert!(lines[0].contains("pane_dead_marker=false"), "{lines:?}");
    assert!(lines[2].contains("pane_dead_marker=true"), "{lines:?}");
}

#[test]
fn concurrent_observations_agree_on_one_first_sighting() {
    use crate::logging::observation::{Change, Observations};
    use crate::test_support::wait::{WAIT_CAP, join_within};
    use std::sync::{Arc, Barrier};

    let observations = Arc::new(Observations::default());
    let barrier = Arc::new(Barrier::new(8));
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let observations = Arc::clone(&observations);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                observations.record("session", "deferred")
            })
        })
        .collect();
    let changes: Vec<_> = handles
        .into_iter()
        .map(|task| join_within(task, WAIT_CAP))
        .collect();
    assert_eq!(
        changes
            .iter()
            .filter(|&&change| change == Change::First)
            .count(),
        1
    );
    assert_eq!(
        changes
            .iter()
            .filter(|&&change| change == Change::Repeated)
            .count(),
        7
    );
}
