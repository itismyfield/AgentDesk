use std::time::Duration;

pub(crate) use super::super::host_deferred_support::*;

async fn retried() {
    tokio::time::sleep(Duration::from_secs(30)).await;
}

#[tokio::test(start_paused = true)]
async fn an_open_turn_defers_the_adoption_and_its_close_adopts_it_without_a_restart() {
    let open = Open::new();
    let _tasks = open.start().await;
    open.assert_waiting("an open turn defers the adoption");
    retried().await;
    open.assert_waiting("the turn is still open");

    use crate::services::tui_o::{
        cutover,
        writer::{activation, test_support::CHANNEL},
    };
    let candidate = cutover::boot_snapshot()
        .unwrap()
        .output_candidate_for_test(CHANNEL)
        .unwrap();
    let logs = crate::logging::tests::capture_logs_with_default_filter(|| {
        let busy = activation::ActivationFacts {
            open_intake: 1,
            ..Default::default()
        };
        assert!(
            activation::activate_with(&open.harness.store, CHANNEL, Ok(busy), &candidate, || Ok(
                Vec::new()
            ))
            .is_err()
        );
    });
    assert!(logs.is_empty(), "{logs}");
    open.close();
    retried().await;
    open.assert_adopted().await;
}
