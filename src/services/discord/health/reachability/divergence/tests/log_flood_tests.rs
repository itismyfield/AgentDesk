use super::super::{RowCoordinateDivergence, observe_row_coordinate_divergence};
use crate::services::discord::health::test_support::LogSink;
use std::time::Duration;

#[derive(Clone, Default)]
struct Logs(LogSink);

impl Logs {
    fn text(&self) -> String {
        String::from_utf8(self.0.0.lock().unwrap().clone()).unwrap()
    }

    fn count(&self, message: &str) -> usize {
        self.text()
            .lines()
            .filter(|line| line.contains(message))
            .count()
    }

    fn capture(&self) -> tracing::subscriber::DefaultGuard {
        crate::logging::test_capture::pin_callsite_interest();
        let writer = self.0.clone();
        tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_max_level(tracing::Level::TRACE)
                .with_writer(move || writer.clone())
                .finish(),
        )
    }
}

const DIVERGENCE: &str = "disagree by file identity";

#[tokio::test(start_paused = true)]
async fn long_turn_pair_stays_within_ten_lines_over_thirty_two_minutes() {
    use crate::services::discord::live_bridge;
    use crate::services::provider::ProviderKind;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 799_320_001;
    let _original = live_bridge::registered_original_for_test(channel).await;
    let dir = tempfile::tempdir().unwrap();
    let row = dir.path().join("row");
    let registry = dir.path().join("registry");
    std::fs::write(&row, "a").unwrap();
    std::fs::write(&registry, "b").unwrap();
    let logs = Logs::default();
    let _capture = logs.capture();
    for tick in 0..=3840 {
        assert!(live_bridge::try_recovery(&ProviderKind::Codex, channel).is_err());
        if tick % 20 == 0 {
            assert_eq!(
                observe_row_coordinate_divergence(
                    "codex",
                    channel,
                    row.to_str(),
                    registry.to_str()
                ),
                RowCoordinateDivergence::Diverged,
            );
        }
        if tick < 3840 {
            tokio::time::advance(Duration::from_millis(500)).await;
        }
    }
    let counts = [
        logs.count("live_original_bridge_deferred"),
        logs.count(DIVERGENCE),
    ];
    assert!(
        counts.iter().sum::<usize>() <= 10,
        "counts={counts:?}\n{}",
        logs.text()
    );
    assert_eq!(counts, [4, 4], "{}", logs.text());
}

#[tokio::test(start_paused = true)]
async fn summary_lines_report_actual_elapsed_since_previous_log() {
    use crate::services::discord::live_bridge;
    use crate::services::provider::ProviderKind;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 799_320_002;
    let _original = live_bridge::registered_original_for_test(channel).await;
    let dir = tempfile::tempdir().unwrap();
    let row = dir.path().join("row");
    let registry = dir.path().join("registry");
    std::fs::write(&row, "a").unwrap();
    std::fs::write(&registry, "b").unwrap();
    let logs = Logs::default();
    let _capture = logs.capture();
    for delay in [0, 600, 675] {
        tokio::time::advance(Duration::from_secs(delay)).await;
        assert!(live_bridge::try_recovery(&ProviderKind::Codex, channel).is_err());
        assert_eq!(
            observe_row_coordinate_divergence("codex", channel, row.to_str(), registry.to_str()),
            RowCoordinateDivergence::Diverged,
        );
    }
    for marker in ["live_original_bridge_deferred", DIVERGENCE] {
        let periods = logs
            .text()
            .lines()
            .filter(|line| line.contains(marker))
            .filter_map(|line| {
                line.split_whitespace().find_map(|field| {
                    field
                        .strip_prefix("since_previous_log_secs=")
                        .map(|value| value.parse::<u64>().unwrap())
                })
            })
            .collect::<Vec<_>>();
        assert_eq!(periods, [0, 600, 675], "{marker}\n{}", logs.text());
    }
}
