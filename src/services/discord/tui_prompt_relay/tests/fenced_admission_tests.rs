use super::*;
use crate::services::discord::{inflight, mailbox_snapshot, make_shared_data_for_tests};
use crate::services::tui_prompt_dedupe as dedupe;

#[test]
fn only_the_exact_dormant_episode_can_reacquire_its_existing_actor_slot() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let root = tempfile::tempdir().unwrap();
    let output = root.path().join("owned-transcript.jsonl");
    let replacement = root.path().join("other-transcript.jsonl");
    for path in [&output, &replacement] {
        std::fs::write(path, "{}\n").unwrap();
    }
    let channel = ChannelId::new(5_951_807);
    let logical = format!("fenced-admission-{}", uuid::Uuid::new_v4());
    dedupe::run_serial_test(async {
        let shared = make_shared_data_for_tests();
        let mut row = InflightTurnState::new(
            ProviderKind::Claude,
            channel.get(),
            None,
            TUI_DIRECT_SYNTHETIC_OWNER_USER_ID,
            channel.get() + 10,
            channel.get() + 10,
            "original input".into(),
            Some("native-source".into()),
            Some(logical),
            Some(output.display().to_string()),
            None,
            0,
        );
        row.turn_source = TurnSource::ExternalInput;
        row.injected_prompt_message_id = Some(row.user_msg_id);
        row.external_turn_id = Some("exact-dormant-input".into());
        row.turn_nonce = Some("exact-dormant-episode".into());
        row.runtime_kind = Some(RuntimeHandoffKind::ClaudeTui);
        row.turn_start_offset = Some(0);
        row.full_response = "undelivered body".into();
        let before = |label| {
            let durable =
                inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel.get())
                    .unwrap_or_else(|| panic!("{label} must preserve the persisted row"));
            serde_json::to_value(durable).unwrap()
        };
        inflight::save_inflight_state(&row).unwrap();
        let original = before("save");
        let saved =
            inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel.get()).unwrap();
        let mut foreign = saved.clone();
        foreign.turn_nonce = Some("other-episode".into());
        assert!(
            capture_dormant_partial(&shared, &foreign, &output)
                .await
                .is_none()
        );
        assert!(
            capture_dormant_partial(&shared, &saved, &replacement)
                .await
                .is_none()
        );
        let gate = shared
            .session_transition_locks
            .lock(channel)
            .try_lock_owned()
            .unwrap();
        assert!(
            capture_dormant_partial(&shared, &saved, &output)
                .await
                .is_none()
        );
        drop(gate);
        assert_eq!(before("refused claim"), original);
        assert!(
            mailbox_snapshot(&shared, channel)
                .await
                .cancel_token
                .is_none()
        );
        assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);

        let resumed = capture_dormant_partial(&shared, &saved, &output)
            .await
            .unwrap();
        assert_eq!(serde_json::to_value(&resumed.row).unwrap(), original);
        assert_eq!(resumed.actor.turn_nonce(), saved.turn_nonce.as_deref());
        let occupied = mailbox_snapshot(&shared, channel).await;
        assert_eq!(
            occupied.active_user_message_id.map(MessageId::get),
            Some(saved.user_msg_id)
        );
        assert!(
            occupied
                .cancel_token
                .as_ref()
                .is_some_and(|actor| Arc::ptr_eq(actor, &resumed.actor))
        );
        assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);
        assert!(
            capture_dormant_partial(&shared, &saved, &output)
                .await
                .is_none()
        );
        assert_eq!(before("accepted claim"), original);

        crate::services::discord::mailbox_finish_turn(&shared, &ProviderKind::Claude, channel)
            .await;
        let mut released = resumed.row;
        released.terminal_delivery_committed = true;
        inflight::save_inflight_state(&released).unwrap();
        let released_bytes = before("completed release");
        let active = shared.restart.global_active.load(Ordering::Relaxed);
        assert!(
            capture_dormant_partial(&shared, &saved, &output)
                .await
                .is_none()
        );
        assert!(
            capture_dormant_partial(&shared, &released, &output)
                .await
                .is_none()
        );
        assert_eq!(before("rejected released claim"), released_bytes);
        assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), active);
        assert!(
            mailbox_snapshot(&shared, channel)
                .await
                .cancel_token
                .is_none()
        );
    });
}
