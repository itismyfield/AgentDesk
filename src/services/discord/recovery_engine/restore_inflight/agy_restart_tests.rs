use std::sync::Arc;

use crate::domain::lifecycle::InflightRestartMode;
use crate::services::discord::outbound::completed_turn_ledger::settled_user_msg_ids;
use crate::services::discord::recovery_engine::{
    interrupted_recovery_message_for_test, o_cut_recorder, restore_inflight_turns,
};
use crate::services::discord::{inflight, make_shared_data_for_tests_with_storage, runtime_store};
use crate::services::observability::events::test_capture;
use crate::services::provider::ProviderKind;
use crate::services::session_host::test_support::InjectedPresenceGuard;
use crate::services::session_host::{HostPresence, HostSessionRef};
use crate::services::turn_host::TurnHost;
use crate::test_support::wait::{WAIT_CAP, poll_within};

#[tokio::test(flavor = "current_thread")]
async fn agy_drain_restart_closes_the_turn_once_without_posting_partial_output_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let provider = ProviderKind::Antigravity;
    let name = "restart-fixture-ag";
    let inferred = provider.build_tmux_session_name(name);
    let _absent =
        InjectedPresenceGuard::set(HostSessionRef::tmux(&inferred), HostPresence::Missing);
    for (channel, partial) in [
        (1_479_833_900_000_000_001, ""),
        (1_479_833_900_000_000_002, "unfinished stream"),
    ] {
        let _outgoing = runtime_store::allocate_and_publish_process_generation_for_tests(true);
        let message = channel + 10;
        let mut row = inflight::InflightTurnState::new(
            provider.clone(),
            channel,
            Some(name.into()),
            7,
            message,
            channel + 20,
            "prompt".into(),
            None,
            None,
            None,
            None,
            0,
        );
        row.session_key = Some(format!("antigravity/fixture/{inferred}"));
        inflight::stamp_process_driver_start(
            &mut row,
            &TurnHost::Tmux,
            inflight::StartEntry::DiscordIntake,
        );
        if !partial.is_empty() {
            row.logical_channel_id = Some(channel - 1);
            row.thread_id = Some(channel);
            row.full_response = partial.into();
        }
        inflight::save_inflight_state_create_new(&row).unwrap();
        let report = inflight::mark_restart_mode_blocking(
            provider.clone(),
            InflightRestartMode::DrainRestart,
        )
        .await;
        assert_eq!(report.marked, 1);
        let marked = inflight::load_inflight_state_read_only(&provider, channel).unwrap();
        let notice = interrupted_recovery_message_for_test(&marked, "");
        let _replacement = runtime_store::allocate_and_publish_process_generation_for_tests(true);
        let mut shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = runtime_store::process_generation();
        shared.settings.write().await.provider = provider.clone();
        let discord = o_cut_recorder::start(channel).await;
        let (_, events) = test_capture::capture_async(async {
            for _ in 0..2 {
                Box::pin(restore_inflight_turns(&discord.http, &shared, &provider)).await;
            }
        })
        .await;
        assert!(
            inflight::load_inflight_state_read_only(&provider, channel).is_none(),
            "channel={channel} events={events:?} calls={:?}",
            discord.calls()
        );
        let turn = crate::db::turns::discord_turn_id(channel, message);
        let outcome: String =
            sqlx::query_scalar("SELECT terminal_outcome FROM turns WHERE turn_id = $1")
                .bind(&turn)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(outcome, "failed");
        let finished: Vec<_> = events
            .iter()
            .filter(|e| e.event_type == "turn_finished" && e.payload["turn_id"] == turn)
            .collect();
        assert_eq!(finished.len(), 1, "{events:?}");
        assert_eq!(finished[0].payload["status"], "failed");
        assert!(!events.iter().any(|e| e.event_type == "relay_delivery"));
        poll_within(
            async || {
                (!discord.contents().is_empty())
                    .then_some(())
                    .ok_or_else(|| "missing interruption notice".to_owned())
            },
            WAIT_CAP,
            "agy restart notice",
        )
        .await
        .unwrap();
        assert_eq!(discord.contents(), [notice]);
        assert!(discord.calls().iter().any(|call| {
            call.route
                .ends_with(&format!("/channels/{channel}/messages"))
                && call.route.starts_with("POST ")
        }));
        assert!(!settled_user_msg_ids(&provider, channel).contains(&message));
    }
    pool.close().await;
    db.drop().await;
}
