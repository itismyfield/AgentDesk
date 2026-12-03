//! The two halves of the backstop: bringing the frontier back under the rotated
//! file's EOF (L4'), and reporting a cap that has stopped being enforced (L4).

use super::*;
use crate::services::discord::inflight::RelayOwnerKind;
use std::sync::atomic::Ordering;

const CAP: u64 = crate::services::tmux_common::JSONL_SIZE_CAP_BYTES;

fn park_frontier(shared: &Arc<SharedData>, channel_id: ChannelId, confirmed: u64) {
    shared
        .tmux_relay_coord(channel_id)
        .confirmed_end_offset
        .store(confirmed, Ordering::Release);
}

/// The realignment succeeds on its first try when nothing owns the incarnation,
/// and the sticky flag is left disarmed.
#[tokio::test]
async fn a_rotation_realigns_a_stale_high_frontier_immediately() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel_id = ChannelId::new(1_479_662_682_909_970_001);
    clear_sticky_frontier_realign(channel_id);
    park_frontier(&shared, channel_id, 21_000_000);

    realign_frontier_after_rotation(
        &shared,
        channel_id,
        "AgentDesk-claude-rot-realign",
        15_000_000,
    )
    .await;

    assert!(
        shared.committed_relay_offset(channel_id) <= 15_000_000,
        "a frontier above the new EOF suppresses every range of the surviving file"
    );
    assert!(
        !sticky_is_armed(channel_id),
        "nothing is left for the per-tick retry to do"
    );
}

/// A frontier above `new_size` is not always the stale-high this rotation left. One
/// of the other resetters can get there first, against the file as it reads after the
/// rewrite, and delivery then advances from where that left it. Re-applying this
/// rotation's `new_size` there would walk the frontier back over ranges already sent,
/// which the second relay path would send again.
#[tokio::test]
async fn a_frontier_realigned_by_another_resetter_is_not_rewound() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel_id = ChannelId::new(1_479_662_682_909_970_005);
    let session = "AgentDesk-claude-rot-realigned-elsewhere";
    clear_sticky_frontier_realign(channel_id);
    park_frontier(&shared, channel_id, 21_000_000);

    // Armed the only way production can arm it: an admission held past the whole
    // retry budget.
    let admission = shared
        .acquire_relay_frontier_mutation(channel_id, shared.relay_frontier_token(channel_id))
        .expect("admission");
    realign_frontier_after_rotation(&shared, channel_id, session, 15_000_000).await;
    assert!(
        sticky_is_armed(channel_id),
        "the budget ran out with the frontier still high"
    );
    drop(admission);

    // Somebody else realigns, and delivery advances from where they landed.
    assert!(
        reset_stale_relay_watermark_if_output_regressed(
            &shared,
            channel_id,
            session,
            16_000_000,
            "test_other_resetter",
        ),
        "the regression is still observable, so the other resetter's reset lands"
    );
    park_frontier(&shared, channel_id, 16_000_000);

    retry_sticky_frontier_realign(&shared, channel_id, session);

    assert_eq!(
        shared.committed_relay_offset(channel_id),
        16_000_000,
        "a frontier realigned after the rotation must not be pulled back to its new_size"
    );
    assert!(
        !sticky_is_armed(channel_id),
        "the stale-high this rotation published is gone, so the retry is finished"
    );
}

fn sticky_is_armed(channel_id: ChannelId) -> bool {
    STICKY_FRONTIER_REALIGN
        .lock()
        .expect("lock")
        .contains_key(&channel_id)
}

/// After 63 `not_owned` refusals, a 105 MB Claude Code transcript triggered a 5x-cap error.
/// Provider-owned files alarm only below 10% free disk. Unproven ownership keeps the cap ladder.
#[test]
fn not_owned_refusals_alarm_only_on_low_disk() {
    use adk_runtime::services::disk_monitor::DiskSpaceSnapshot;
    let path = std::env::temp_dir().join("adk-8472-not-owned-transcript.jsonl");
    let path = path.to_str().expect("utf-8 temp path");
    std::fs::File::create(path)
        .and_then(|file| file.set_len(CAP * 5 + 1))
        .expect("sparse 5x-cap transcript");
    let provider = RotationBusyTerm::NotOwned {
        provider_owned: true,
    };
    let errors_at = |free_bytes: u64, refusals: usize| {
        (0..refusals)
            .filter(|_| {
                record_rotation_refusal_with_disk(path, provider, || {
                    Some(DiskSpaceSnapshot {
                        free_bytes,
                        total_bytes: 100,
                    })
                }) == Some(RotationRefusalLevel::Error)
            })
            .count()
    };
    assert_eq!(errors_at(50, 63), 0, "ample disk: no alarm");
    assert_eq!(errors_at(9, 2), 1, "under 10% free: once per low-disk run");
    ROTATION_REFUSAL_LADDERS.lock().unwrap().remove(path);
    let unknown = record_rotation_refusal_with_disk(
        path,
        RotationBusyTerm::NotOwned {
            provider_owned: false,
        },
        || None,
    );
    ROTATION_REFUSAL_LADDERS.lock().unwrap().remove(path);
    let _ = std::fs::remove_file(path);
    assert_eq!(
        unknown,
        Some(RotationRefusalLevel::Error),
        "unknown owner keeps the 5x rung"
    );
}
