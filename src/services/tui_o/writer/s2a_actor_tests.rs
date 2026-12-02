use super::*;
use crate::services::tui_o::store::InitSource;
use crate::services::tui_o::store::codex_provenance::submit_floor::tests as fixture;
use crate::services::tui_o::store::fault::{self, Step};
use crate::services::tui_o::writer::actor::codex_submission::Operation;
use crate::services::tui_o::writer::host::{ManagedWriterHandle, start_managed};
use std::sync::atomic::AtomicUsize;

async fn s2b1a_host() -> (
    Harness,
    Arc<TestIo>,
    Arc<Readiness>,
    Vec<ManagedWriterHandle>,
    crate::services::tui_o::shadow::SourceId,
) {
    let mut source = None;
    let harness = Harness::build_channel(CHANNEL, |root| {
        let native = fixture::native_file(root);
        let bytes = std::fs::read(&native.path).unwrap();
        source = Some(native.clone());
        vec![InitSource {
            source_id: native,
            delivery_start: bytes.len() as u64,
            prefix_hash: hex::encode(Sha256::digest(&bytes)),
        }]
    });
    let source = source.unwrap();
    p5_log(
        harness._runtime.path(),
        CHANNEL,
        &p5_event(CHANNEL, "codex", p5::BindingTarget::Source(source.clone())),
    );
    harness.gate.acquired();
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    p5::set_test_root(Some(harness._runtime.path()));
    let handles = start_managed(
        ShadowProvider::Codex,
        true,
        cutover::boot_ownership(),
        || HostParts {
            io: Arc::clone(&io),
            runtime_root: Some(root(&harness)),
            gate: Arc::clone(&harness.gate),
            readiness: Arc::clone(&ready),
        },
    );
    assert_eq!(handles.len(), 1);
    polls(3).await;
    assert!(ready.accepts(CHANNEL));
    (harness, io, ready, handles, source)
}

#[tokio::test(start_paused = true)]
async fn s2b1a_same_claim_restart_rejects_delayed_typed_prepare_before_submit() {
    let _selected = test_override::force_candidates(&[(CHANNEL, CodexTui)]);
    let (harness, io, ready, mut handles, source) = s2b1a_host().await;
    let a = ready.submission(CHANNEL).unwrap();
    let launch = fixture::launch(CHANNEL, &source);
    let floor = fixture::native_floor(launch.clone(), harness.channel().cursor(&source).unwrap());
    let delayed = a
        .request_for_test(Operation::Capture(Box::new((
            launch.clone(),
            floor.execution_for_test().clone(),
        ))))
        .await
        .unwrap();
    let generation = handles[0].generation();
    let failed = fault::plant(
        root(&harness).as_path(),
        Step::Write,
        std::io::ErrorKind::StorageFull,
        Some(1),
    );
    let mut next_launch = launch.clone();
    next_launch.episode.user_message_id += 1;
    next_launch.episode.turn_nonce = "successor-turn".into();
    assert!(
        a.request_for_test(Operation::Capture(Box::new((
            next_launch,
            floor.execution_for_test().clone()
        ))))
        .await
        .is_err()
    );
    drop(failed);
    let mut b = None;
    for _ in 0..60 {
        polls(1).await;
        if let Some(port) = ready.submission(CHANNEL)
            && !port.same_run(&a)
            && ready.accepts(CHANNEL)
        {
            b = Some(port);
            break;
        }
    }
    let b = b.unwrap_or_else(|| panic!("recovery: {:?}", io.alarms.0.lock().unwrap()));
    assert_eq!(handles[0].generation(), generation);
    let submits = AtomicUsize::new(0);
    assert!(
        ready
            .with_prepared_reply(CHANNEL, delayed, |_| {
                submits.fetch_add(1, Ordering::SeqCst);
            })
            .is_err(),
        "same-generation A prepare cannot authorize B input"
    );
    assert_eq!(submits.load(Ordering::SeqCst), 0);
    let current = b
        .request_for_test(Operation::Capture(Box::new((
            launch,
            floor.execution_for_test().clone(),
        ))))
        .await
        .unwrap();
    ready
        .with_prepared_reply(CHANNEL, current, |prepared| {
            assert_eq!(
                prepared.floor_for_test().execution_for_test(),
                floor.execution_for_test()
            );
            assert_eq!(
                prepared.floor_for_test().checkpoint_for_test(),
                floor.checkpoint_for_test()
            );
            submits.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
    assert_eq!(submits.load(Ordering::SeqCst), 1);
    assert!(harness.port.posts().is_empty());
    handles.pop().unwrap().stop_and_join().await.unwrap();
}
