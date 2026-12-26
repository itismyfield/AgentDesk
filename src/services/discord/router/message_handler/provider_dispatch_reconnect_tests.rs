use crate::db::dispatched_sessions::hosted_execution::HostedState;
use crate::services::discord::recovery_engine::session_reader::reconnect_restarted_sessions_forced;
use crate::services::provider::ProviderKind;
use crate::services::session_host::{HostKind, hosted_turn_launch::tests::Rig};
use crate::services::tui_prompt_dedupe as dedupe;
use std::sync::Arc;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_reconnects_a_running_core_session_and_retires_an_ended_one_pg() {
    for (kind, channel) in [(HostKind::HerdrCore, 75832301), (HostKind::Rex, 75832302)] {
        let rig = Rig::start(kind, ProviderKind::Claude, channel).await;
        rig.answers();
        rig.turn().unwrap();
        let record = rig.record();
        let logical = &record.owner.logical_key;
        let nonce = &record.execution_nonce;
        let restart = || {
            dedupe::release_hosted_execution(logical, nonce);
            dedupe::binding_events::forget_channel_for_tests(channel);
            let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(
                Some(rig.pool.clone()),
            );
            let runtime = Arc::get_mut(&mut shared).unwrap();
            runtime.token_hash = record.owner.discord_token_hash.clone();
            runtime.restart.current_generation = 1;
            tokio::task::block_in_place(|| {
                reconnect_restarted_sessions_forced(&shared, &ProviderKind::Claude)
            });
            dedupe::admitted_hosted_source_at(channel, logical, nonce)
        };
        assert!(restart(), "{kind:?}");
        assert_eq!(rig.record().state, HostedState::Bound);
        rig.core(kind).world().sessions[0].end(Some(0));
        assert!(!restart(), "{kind:?}");
        assert_eq!(rig.record().state, HostedState::Retired);
        assert_eq!(rig.core(kind).world().sessions[0].typed.len(), 1);
    }
}
