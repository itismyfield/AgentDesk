//! The two halves of the backstop: bringing the frontier back under the rotated
//! file's EOF (L4'), and reporting a cap that has stopped being enforced (L4).

use super::*;
use crate::services::session_host;

const CAP: u64 = crate::services::tmux_common::JSONL_SIZE_CAP_BYTES;

/// The regression that keying the sticky flag on the reset's return value would
/// reintroduce. An ordinary rotation — no regression to observe — makes
/// `reset_stale_...` answer `false` for a reason that has nothing to do with
/// being declined, and a bare-bool key would arm the flag on every such rotation
/// and then never release it, because the retries keep answering `false` too.
#[tokio::test]
async fn an_ordinary_rotation_does_not_arm_the_sticky_retry() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel_id = ChannelId::new(900_000_000_084_799_001);
    assert_eq!(channel_id.get() / 1_000, 900_000_000_084_799);
    clear_sticky_frontier_realign(channel_id);
    assert_eq!(
        shared.committed_relay_offset(channel_id),
        0,
        "a channel with no confirmed delivery yet"
    );

    realign_frontier_after_rotation(
        &shared,
        channel_id,
        "AgentDesk-claude-rot-ordinary",
        15_000_000,
    )
    .await;

    assert!(
        !sticky_is_armed(channel_id),
        "there was no regression, so there is nothing to keep retrying"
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

#[cfg(unix)]
#[test]
fn s2a1_rotation_rename_reset_gap_refusal_cancel_retry_and_old_fd_are_fenced() {
    use crate::services::cluster::stream_relay::source_read_proof::{ReadVersion, SourceReadProof};
    use crate::services::tmux_common as tc;
    let _host = crate::config::pin_runtime_host_for_test();
    let session = "s2a1-rotation-gap";
    let channel = ChannelId::new(59_960_501);
    let path = std::path::PathBuf::from(session_host::session_temp_path(session, "jsonl"));
    let bytes = b"{\"type\":\"assistant\"}\n".repeat(40);
    std::fs::write(&path, &bytes).expect("owned source");
    crate::services::tmux_common::spawn_markers::stamp_session_generation_marker(session)
        .expect("generation");
    let generation =
        crate::services::tmux_common::spawn_markers::read_generation_file_mtime_ns(session);
    let pin = session_host::with_tmux_source_authority(session, |authority| authority.pin())
        .expect("pin");
    let fd = Arc::new(std::fs::File::open(&path).expect("original fd"));
    let proof = SourceReadProof::capture(
        fd.clone(),
        path.clone(),
        pin.clone(),
        0..bytes.len() as u64,
        &bytes,
        ReadVersion::from_fd(&fd).expect("version"),
        (generation, 0),
    )
    .expect("proof");
    let seal = proof.seal_prefix_for_test().expect("prefix");
    let shared = crate::services::discord::make_shared_data_for_tests();
    let coord = shared.tmux_relay_coord(channel);
    assert_eq!(
        format!(
            "{:?}",
            coord.publish_confirmed_for_tests(bytes.len() as u64, generation, 0, Some(&seal))
        ),
        "Published"
    );
    let mut context = RotationIdleContext {
        shared: shared.clone(),
        provider: ProviderKind::Claude,
        channel_id: channel,
        current_offset: bytes.len() as u64,
        all_data_is_empty: false,
    };
    assert!(matches!(
        rotate_owned_jsonl(path.to_str().unwrap(), session, channel, 200, 100, &context)
            .expect("refusal"),
        RotationOutcome::Refused(_)
    ));
    assert_eq!(std::fs::read(&path).expect("unchanged"), bytes);
    assert!(
        pin.is_current_for_test(),
        "refused rotation does not mutate the source"
    );
    context.all_data_is_empty = true;
    let watched = coord.clone();
    let previous = pin.clone();
    let reached = std::rc::Rc::new(std::cell::Cell::new(false));
    let observed = reached.clone();
    tc::ROTATION_AFTER_RENAME.with_borrow_mut(|hook| {
        *hook = Some(Box::new(move || {
            observed.set(true);
            assert!(
                !previous.is_current_for_test(),
                "revision changes before rename publishes"
            );
            assert_eq!(
                watched.frontier_tuple_for_tests().0,
                bytes.len() as u64,
                "reset has not run"
            );
            assert!(
                watched.reset_state.try_lock().is_ok(),
                "coherence guard does not cover file IO"
            );
        }))
    });
    let RotationOutcome::Rotated(new_size) =
        rotate_owned_jsonl(path.to_str().unwrap(), session, channel, 200, 100, &context)
            .expect("rotation")
    else {
        panic!("idle owned rotation must run")
    };
    assert!(reached.get());
    assert!(!pin.is_current_for_test());
    assert!(
        !seal.is_current(),
        "a retained old fd cannot certify the replacement"
    );
    let current = session_host::with_tmux_source_authority(session, |authority| authority.pin())
        .expect("new pin");
    let admission = shared
        .acquire_relay_frontier_mutation(channel, shared.relay_frontier_token(channel))
        .expect("admission");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(30),
                realign_frontier_after_rotation(&shared, channel, session, new_size)
            )
            .await
            .is_err(),
            "cancel a refused reset retry"
        );
        assert!(!pin.is_current_for_test());
        assert!(current.is_current_for_test());
        realign_frontier_after_rotation(&shared, channel, session, new_size).await;
        assert!(
            sticky_is_armed(channel),
            "admission refusal exhausts retry budget"
        );
    });
    retry_sticky_frontier_realign(&shared, channel, session);
    assert!(sticky_is_armed(channel));
    assert!(!pin.is_current_for_test());
    drop(admission);
    retry_sticky_frontier_realign(&shared, channel, session);
    assert!(!sticky_is_armed(channel));
    assert!(coord.frontier_tuple_for_tests().0 <= new_size);
    assert_eq!(coord.frontier_tuple_for_tests().2, 1);
    assert!(!coord.frontier_tuple_for_tests().3);
    assert!(!pin.is_current_for_test());
    assert!(
        current.is_current_for_test(),
        "reset cannot restore or replace the source revision"
    );
    tc::cleanup_session_temp_files(session);
}
