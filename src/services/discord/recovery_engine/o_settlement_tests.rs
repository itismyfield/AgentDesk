use super::*;
use crate::services::discord::outbound::{
    completed_turn_ledger, o_delivery_evidence::tests::Fixture,
};
use crate::services::tui_o::cutover::test_override::force_channels;

#[tokio::test]
async fn i7441b_recovery_early_o_return_preserves_context_without_marker_receipt() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    {
        let f = Fixture::new(744185, ProviderKind::Claude, &["body"]).await;
        let http = f.http().await;
        let shared = crate::services::discord::make_shared_data_for_tests();
        let selected = [(
            f.row.channel_id,
            crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
        )];
        let _o = force_channels(&selected);

        inflight::save_inflight_state(&f.row).unwrap();
        let recovered = inflight::load_inflight_state(&ProviderKind::Claude, f.row.channel_id)
            .expect("captured recovery row");
        let transport = |_| -> std::future::Ready<RecoveryRelayOutcome> {
            panic!("O-owned capture must not construct or send a legacy answer");
        };
        let settle = super::idle_captured_response::settle_ready_without_output;
        let pending = runtime_store::runtime_root()
            .unwrap()
            .join("discord_pending_o_deliveries/claude")
            .join(format!("{}.json", f.row.channel_id));
        let fault = runtime_store::rename_fault::Armed::new(&pending);
        assert!(!settle(&shared, &ProviderKind::Claude, &recovered, transport).await);
        assert_eq!(fault.evidence().1.len(), 1);
        assert_eq!(
            inflight::load_inflight_state(&ProviderKind::Claude, f.row.channel_id)
                .unwrap()
                .save_generation,
            recovered.save_generation
        );
        drop(fault);
        assert!(settle(&shared, &ProviderKind::Claude, &recovered, transport).await);
        assert!(
            completed_turn_ledger::read_ledger(&ProviderKind::Claude, f.row.channel_id).is_none()
        );
        assert!(inflight::load_inflight_state(&ProviderKind::Claude, f.row.channel_id).is_none());
        completed_turn_ledger::o_pending::project(&shared, &ProviderKind::Claude, f.row.channel_id)
            .await;
        assert!(
            completed_turn_ledger::settled_user_msg_ids(&ProviderKind::Claude, f.row.channel_id)
                .contains(&f.row.user_msg_id)
        );
        assert_eq!(f.sends.load(std::sync::atomic::Ordering::SeqCst), 0);
        drop(http);
    }
}
