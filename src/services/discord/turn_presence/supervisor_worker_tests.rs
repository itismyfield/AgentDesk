use super::*;

// Yield runnable workers without allowing the paused clock to jump to another tick.
async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn panicked_channel_respawns_on_next_tick_without_duplicating_healthy_worker() {
    let channel = 6_209_001;
    let healthy = channel + 1;
    let fake = Fake::new(&[channel, healthy], BUSY);
    let reads = Arc::new(Mutex::new(Vec::new()));
    let seen = reads.clone();
    *lock(&fake.reader) = Some(Arc::new(move |current| {
        let first = {
            let mut seen = lock(&seen);
            let first = !seen.contains(&current);
            seen.push(current);
            first
        };
        assert!(!(current == channel && first), "injected worker panic");
        Reading::unwatched_for_tests(BUSY, Some("pane"), Some("/t.jsonl"))
    }));
    let run = supervise(&fake);
    settle().await;
    let mut initial = lock(&reads).clone();
    initial.sort_unstable();
    assert_eq!(initial, [channel, healthy]);
    tokio::time::advance(TICK - Duration::from_millis(1)).await;
    settle().await;
    assert_eq!(lock(&reads).len(), 2, "no restart before the tick");
    tokio::time::advance(Duration::from_millis(1)).await;
    settle().await;
    let seen = lock(&reads).clone();
    assert_eq!(seen.iter().filter(|&&c| c == channel).count(), 2);
    assert_eq!(seen.iter().filter(|&&c| c == healthy).count(), 2);
    assert_eq!(fake.typed_secs(channel), [TICK.as_secs()]);
    run.abort();
    assert!(run.await.unwrap_err().is_cancelled());
}
