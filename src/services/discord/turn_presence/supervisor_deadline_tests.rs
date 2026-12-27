use super::*;
use adk_runtime::services::tui_o::turn_mode::TestConfirmation;

fn successes(fake: &Fake, channel: u64) -> Vec<Duration> {
    lock(&fake.succeeded)
        .iter()
        .filter_map(|&(c, at)| (c == channel).then_some(at))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_slow_channel_does_not_delay_another_channels_idle_or_generation() {
    for (slow, fast) in [(6_200_017, None), (6_200_018, Some(6_200_019))] {
        let channels: Vec<_> = std::iter::once(slow).chain(fast).collect();
        let _confirmed: Vec<_> = channels
            .iter()
            .copied()
            .map(TestConfirmation::new)
            .collect();
        let fake = Fake::new(&channels, BUSY);
        let run = supervise(&fake);
        wait(1).await;
        lock(&fake.read_delay).insert(slow, Duration::from_secs(20));
        wait(9).await;
        if let Some(fast) = fast {
            fake.set(fast, IDLE);
        }
        wait(3).await;
        assert_eq!(successes(&fake, slow), [0, 1, 2].map(|n| TYPING_EVERY * n));
        assert_eq!(typing_counts(slow), (3, 0));
        if let Some(fast) = fast {
            assert_eq!(status(fast).unwrap()["activity"], "idle");
            fake.set(fast, BUSY);
            wait(TYPING_EVERY.as_secs() * 2 + 1).await;
            assert_eq!(
                successes(&fake, fast),
                [
                    Duration::ZERO,
                    TYPING_EVERY,
                    Duration::from_secs(15),
                    Duration::from_secs(15) + TYPING_EVERY,
                ]
            );
            assert_eq!(status(fast).unwrap()["generation"], 3);
            assert_eq!(typing_counts(fast), (4, 0));
        }
        run.abort();
        assert!(run.await.unwrap_err().is_cancelled());
        let ticks = fake.since().as_secs() / TYPING_EVERY.as_secs();
        assert_eq!(
            successes(&fake, slow),
            (0..=ticks)
                .map(|n| Duration::from_secs(TYPING_EVERY.as_secs() * n))
                .collect::<Vec<_>>()
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_429_keeps_the_retry_backoff_and_idle_cancels_it() {
    let (retry, stop) = (6_200_022, 6_200_023);
    let _confirmed = (TestConfirmation::new(retry), TestConfirmation::new(stop));
    let fake = Fake::new(&[retry, stop], BUSY);
    lock(&fake.typing_errors).extend([(retry, "429".into()), (stop, "429".into())]);
    let run = supervise(&fake);
    wait(10).await;
    assert_eq!(typing_counts(retry), (0, 0));
    assert_eq!(status(retry).unwrap()["typing"]["last_error"], "429");
    fake.set(stop, IDLE);
    lock(&fake.typing_errors).clear();
    wait(19).await;
    assert_eq!(fake.typed_secs(retry), [0]);
    wait(2).await;
    run.abort();
    assert_eq!(fake.typed_secs(retry), [0, 30]);
    assert_eq!(fake.typed_secs(stop), [0]);
    assert_eq!(successes(&fake, retry), [Duration::from_secs(30)]);
    assert_eq!(typing_counts(retry), (1, 0));
}
