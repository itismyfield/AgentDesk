use super::{Duration, inflight, wait_for};
use std::future::Future;
use tokio::sync::broadcast::{Receiver, error::TryRecvError};

pub(super) fn drain(finalized: &mut Receiver<inflight::InflightSignal>, channel: u64) -> Vec<u64> {
    let mut completed = Vec::new();
    loop {
        match finalized.try_recv() {
            Ok(inflight::InflightSignal::Completed {
                channel_id,
                turn_id,
            }) if channel_id == channel => {
                completed.push(turn_id);
            }
            Ok(_) => {}
            Err(TryRecvError::Empty) => return completed,
            Err(error) => panic!("completion evidence was lost: {error:?}"),
        }
    }
}

fn add_completions(
    finalized: &mut Receiver<inflight::InflightSignal>,
    channel: u64,
    turn_ids: &[u64],
    counts: &mut [usize],
) {
    for completed in drain(finalized, channel) {
        if let Some(index) = turn_ids.iter().position(|turn_id| *turn_id == completed) {
            counts[index] += 1;
        }
    }
}

pub(super) async fn wait(
    finalized: &mut Receiver<inflight::InflightSignal>,
    channel: u64,
    turn_ids: &[u64],
    settle: impl Future<Output = ()>,
) -> usize {
    assert!(!turn_ids.is_empty(), "a positive wait needs an owning turn");
    for (index, turn_id) in turn_ids.iter().enumerate() {
        assert!(
            !turn_ids[..index].contains(turn_id),
            "completion targets must name distinct owning turns"
        );
    }
    let mut counts = vec![0; turn_ids.len()];
    assert!(
        wait_for(Duration::from_secs(5), || {
            add_completions(finalized, channel, turn_ids, &mut counts);
            counts.iter().all(|count| *count > 0)
        })
        .await,
        "the delivered answers must complete every owning turn: {turn_ids:?}, counts={counts:?}"
    );
    // Keep duplicate signals visible after the actual fixture's post-completion poll window.
    settle.await;
    add_completions(finalized, channel, turn_ids, &mut counts);
    counts.into_iter().sum()
}
