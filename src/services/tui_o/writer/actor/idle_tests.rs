use super::*;

fn logged(ticks: &[(Option<&'static str>, bool, Offer, bool)]) -> String {
    let log = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(log.reopen().unwrap())
        .finish();
    let mut seen = Observations::new();
    seen.opened -= Duration::from_secs(60);
    let opened = seen.opened;
    tracing::subscriber::with_default(subscriber, || {
        for (index, &(blocked, same, offer, skipped)) in ticks.iter().enumerate() {
            seen.opened = if index + 1 == ticks.len() {
                opened
            } else {
                tokio::time::Instant::now()
            };
            seen.add(7, blocked, same, offer, skipped);
        }
    });
    assert_eq!(seen.ticks, 0, "a closed window starts over");
    assert!(seen.blocked.is_empty());
    std::fs::read_to_string(log.path()).unwrap()
}

#[tokio::test(start_paused = true)]
async fn only_a_channel_that_missed_rest_logs_its_reasons() {
    tokio::time::advance(Duration::from_secs(120)).await;
    let rested = (None, true, Offer::Unchanged, true);
    assert_eq!(logged(&[rested, rested]), "");

    let log = logged(&[
        rested,
        (Some("unsealed"), false, Offer::Unchanged, false),
        (Some("unsealed"), false, Offer::Due, false),
        (Some("debt"), false, Offer::Unchanged, false),
        (None, false, Offer::Unchanged, false),
        (None, true, Offer::Due, false),
    ]);
    for field in [
        "[tui_o] writer idle observations",
        "channel=7 ticks=6 can_skip=3 stamp_skipped=1",
        "offer_due=2 offer_retry=0 stamp_changed=1",
        "blocked={\"debt\": 1, \"unsealed\": 2}",
    ] {
        assert!(log.contains(field), "{field}: {log}");
    }

    #[cfg(unix)]
    assert!(logged(&[(None, true, Offer::Retry, false)]).contains("offer_retry=1"));
}
