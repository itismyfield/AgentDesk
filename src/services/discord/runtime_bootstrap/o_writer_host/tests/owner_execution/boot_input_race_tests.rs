//! Actual live dispatch, the existing catch-up enqueue boundary, and persisted queue restore.
//! Native provider execution remains the parent fixture's counted boundary.
use super::*;
use crate::services::discord::queue_io::cancel_backstop_test_support::KickoffCompletion;
use crate::services::turn_orchestrator::Intervention;

const CAP: Duration = Duration::from_secs(5);
fn channel(f: &Fixture) -> serenity::ChannelId {
    serenity::ChannelId::new(f.channel)
}

fn one_original(f: &Fixture) -> Intervention {
    let disk = f.disk();
    assert_eq!(disk.len(), 1);
    assert_eq!(disk[0].message_id.get(), f.message);
    assert_eq!(disk[0].text, "one boot original");
    assert_eq!(
        disk[0].source_message_ids,
        [serenity::MessageId::new(f.message)]
    );
    disk.into_iter().next().unwrap()
}

fn source_generations(item: &Intervention) -> Vec<serde_json::Value> {
    item.source_message_queued_generations.iter().map(|source| serde_json::json!({
        "message_id": source.message_id.get(), "queued_generation": source.queued_generation,
        "enqueued_at_epoch_us": source.enqueued_at_epoch_us, "preserve_on_cancel": source.preserve_on_cancel,
        "route": source.route, "origin": source.origin, "origin_id": source.origin_id,
    })).collect()
}

async fn one_effect(f: &Fixture, done: &KickoffCompletion, snapshot_count: usize) {
    done.post_enqueue_snapshots(1, snapshot_count, CAP).await;
    assert_eq!(
        f.effects.load(Ordering::SeqCst),
        1,
        "one provider-boundary call, rather than physical native key evidence"
    );
    assert!(
        f.disk().is_empty(),
        "the actual queue drain took the one original"
    );
}

struct ReleaseOnDrop(Arc<tokio::sync::Semaphore>);
impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        self.0.add_permits(1);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn writer_boot_same_canonical_live_redelivery_keeps_one_original_pg() {
    scenario(
        "race_tests::writer_boot_same_canonical_live_redelivery_keeps_one_original_pg",
        73_369_532,
        "mac-a",
        |f| {
            Box::pin(async move {
                let done = KickoffCompletion::install(channel(f));
                f.live(ProviderKind::Claude).await.unwrap();
                let first = one_original(f);
                f.live(ProviderKind::Claude).await.unwrap();
                let second = one_original(f);
                assert_eq!(source_generations(&first), source_generations(&second));
                assert_eq!(first.pending_uploads, second.pending_uploads);
                assert_eq!(f.effects.load(Ordering::SeqCst), 0);
                assert_eq!(
                    f.checkpoints.load(Ordering::SeqCst),
                    2,
                    "the same live source receives the existing durable duplicate outcome twice"
                );
                f.release.add_permits(1);
                one_effect(f, &done, 1).await;
            })
        },
    )
    .await;
}
