use super::*;

// The verified binding fixture is local to the runtime thread.
#[tokio::test]
async fn n1a_collector_status_tick_cannot_recreate_confirmed_row() {
    let test = "n1a_collector_status_tick_cannot_recreate_confirmed_row";
    if !isolated_in("n1a_turn_mode_tests", test, &[]) {
        return;
    }
    let seed = format!("{}{}{}", user("earlier"), said("delivered"), stop());
    let mut h = Harness::new(6325, &seed).await;
    let confirmed = crate::services::tui_o::turn_mode::TestConfirmation::new(h.channel.get());
    let frontier = h.bind_claude_transcript();
    h.commit(0, frontier);
    h.take_tmux_calls();
    let tick = crate::services::tui_o::turn_mode::test_tick::signal(h.channel.get());
    h.spawn(frontier);
    h.append_claude_progress("direct", "still streaming");
    tokio::time::timeout(Duration::from_secs(30), tick)
        .await
        .unwrap()
        .unwrap();
    assert!(
        h.row().is_none(),
        "collector→status tick must leave confirmed channel row absent"
    );
    assert!(
        !h.take_tmux_calls()
            .iter()
            .any(|c| c.starts_with("capture-pane")),
        "turn mode gates pane capture"
    );
    h.cancel();
    let task = h.watcher.take().unwrap().task;
    task.abort();
    let _ = task.await;
    drop(confirmed);

    let mut legacy = Harness::new(6326, &seed).await;
    let frontier = legacy.bind_claude_transcript();
    legacy.commit(0, frontier);
    legacy.pane("idle");
    legacy.take_tmux_calls();
    let tick = crate::services::tui_o::turn_mode::test_tick::signal(legacy.channel.get());
    legacy.spawn(frontier);
    legacy.append_claude_progress("direct", "still streaming");
    tokio::time::timeout(Duration::from_secs(30), tick)
        .await
        .unwrap()
        .unwrap();
    assert!(
        legacy.row().is_some(),
        "unconfirmed collector retains its row producer"
    );
    assert!(
        !legacy
            .take_tmux_calls()
            .iter()
            .any(|c| c.starts_with("capture-pane")),
        "streaming recovery uses the transcript with an idle pane"
    );
    legacy.cancel();
    let task = legacy.watcher.take().unwrap().task;
    task.abort();
    let _ = task.await;
}
