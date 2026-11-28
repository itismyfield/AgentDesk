use std::time::Duration;

use super::*;
use crate::services::session_host::{
    HostKind, InteractiveSessionHost, NativeEnd, OwedKind, OwedOutput, OwedOutputRead, host_for,
};

async fn fresh_read(
    host: &dyn InteractiveSessionHost,
    owed: Undelivered,
    ended: NativeEnd,
) -> OwedOutput {
    const CHANNEL: u64 = 73_369_226;
    const GENERATION: i64 = 17;
    let readiness = Arc::new(Readiness::default());
    let claim = readiness.claim(CHANNEL).unwrap();
    let (publish, published) = watch::channel(Some(Undelivered::default()));
    let demand = Demand::default();
    let (stop, stopping) = watch::channel(false);
    readiness.track(
        CHANNEL,
        Arc::new(OwnershipGate::for_execution(GENERATION)),
        (
            watch::channel(true).1,
            watch::channel(Some(0)).1,
            OwedView {
                published,
                demand: demand.clone(),
            },
            stopping,
        ),
    );
    let runtime_root = tempfile::tempdir().unwrap();
    let request = OwedOutputRead {
        channel: CHANNEL,
        generation: GENERATION,
        readiness: &readiness,
        runtime_root: runtime_root.path(),
        native_end: ended,
        limit: Duration::from_secs(2),
    };
    assert_eq!(
        host.owed_output(OwedOutputRead {
            generation: GENERATION + 1,
            ..request
        })
        .await,
        OwedOutput::Unknown
    );
    let (read, published) = tokio::join!(
        host.owed_output(request),
        tokio::time::timeout(Duration::from_secs(2), async {
            while !demand.wanted() {
                tokio::task::yield_now().await;
            }
            publish
                .send(Some(Undelivered { asked: 1, ..owed }))
                .unwrap();
        })
    );
    published.expect("the host requested a fresh publication");
    stop.send(true).unwrap();
    assert_eq!(host.owed_output(request).await, OwedOutput::Unknown);
    claim.release();
    assert_eq!(host.owed_output(request).await, OwedOutput::Zero);
    let unavailable = runtime_root.path().join("unavailable-runtime");
    assert_eq!(
        host.owed_output(OwedOutputRead {
            runtime_root: &unavailable,
            ..request
        })
        .await,
        OwedOutput::Unknown,
    );
    read
}

#[tokio::test]
async fn tmux_owed_output_reads_its_generation() {
    let host = host_for(HostKind::Tmux);
    let owed = Undelivered {
        owed: 1,
        unsealed: 1,
        ..Undelivered::default()
    };
    assert_eq!(
        fresh_read(host, owed, NativeEnd::Live).await,
        OwedOutput::Draining(vec![OwedKind::Owed, OwedKind::Unsealed])
    );
}

#[tokio::test]
async fn herdr_owed_output_reads_its_generation() {
    let host = host_for(HostKind::Herdr);
    let owed = Undelivered {
        unsealed: 1,
        ..Undelivered::default()
    };
    assert_eq!(
        fresh_read(host, owed, NativeEnd::Ended).await,
        OwedOutput::Terminal
    );
}
