use std::time::Duration;

pub(crate) use super::super::host_deferred_support::*;

/// Long enough for the host to see a change, wait out its quiet period and retry.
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

    open.close();
    retried().await;
    open.assert_adopted().await;
}
