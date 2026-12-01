use crate::services::discord::inflight::InflightTurnState;
use crate::services::discord::scheduled_turn::ScheduledTurnMark;
use crate::services::provider::ProviderKind;
use crate::services::scheduled_messages::turn_completion::ScheduledTurnOutcome;
use crate::services::scheduled_messages::turn_completion::tests::{
    launch_agent_delivery, stored_outcome,
};

fn row(channel_id: u64, mark: ScheduledTurnMark) -> InflightTurnState {
    let mut state = InflightTurnState::new(
        ProviderKind::Claude,
        channel_id,
        None,
        7,
        channel_id + 1,
        channel_id + 2,
        "scheduled prompt".to_string(),
        Some("snapshot-provider-session".to_string()),
        None,
        None,
        None,
        0,
    );
    state.scheduled = mark;
    state
}

fn scheduled(
    turn_id: &str,
    isolated: bool,
    outcome: Option<ScheduledTurnOutcome>,
) -> ScheduledTurnMark {
    ScheduledTurnMark::Scheduled {
        turn_id: turn_id.to_string(),
        isolated,
        outcome,
    }
}

/// Restart right after a delivered snapshot answer's commit but before its
/// postlude record: the boot scan settles it before the committed row is cleared.
#[tokio::test]
async fn restart_after_the_delivery_commit_settles_the_turn_without_resending_pg() {
    use crate::services::discord::host_teardown_fixture_test_host::shared_on;
    use crate::services::discord::host_teardown_gate::test_support::{Stored, channel_key, seed};
    use crate::services::discord::recovery_engine::{o_cut_recorder, restore_inflight_turns};
    use crate::services::session_host::test_support::{
        InjectedLivenessGuard, InjectedPresenceGuard,
    };
    use crate::services::session_host::{HostLiveness, HostPresence, HostSessionRef};

    let _root = crate::config::TestRuntimeRootGuard::new();
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let launched =
        launch_agent_delivery(&pool, "restart-c3", "restart-c3-turn", true, "fail").await;
    let shared = shared_on(&pool).await;
    let provider = ProviderKind::Claude;
    let channel = 1_479_742_000_000_000_001_u64;
    let name = provider.build_tmux_session_name("i7420-restart-c3");
    seed(
        &pool,
        &channel_key(&shared, &name),
        &name,
        channel,
        Stored::Legacy,
    )
    .await;
    let _pane = InjectedLivenessGuard::set(HostSessionRef::tmux(&name), HostLiveness::Live);
    let _presence = InjectedPresenceGuard::set(HostSessionRef::tmux(&name), HostPresence::Present);
    let mut state = row(
        channel,
        scheduled(
            "restart-c3-turn",
            true,
            Some(ScheduledTurnOutcome::Delivered),
        ),
    );
    state.tmux_session_name = Some(name.clone());
    state.born_generation = 0;
    state.full_response = "the scheduled snapshot answer".to_string();
    state.response_sent_offset = state.full_response.len();
    state.terminal_delivery_committed = true;
    crate::services::discord::inflight::save_inflight_state_create_new(&state).unwrap();
    let discord = o_cut_recorder::start(channel).await;

    restore_inflight_turns(&discord.http, &shared, &provider).await;

    assert_eq!(
        stored_outcome(&pool, "restart-c3-turn").await.as_deref(),
        Some("delivered")
    );
    assert!(crate::services::discord::inflight::load_inflight_state(&provider, channel).is_none());
    assert!(
        discord.contents().is_empty(),
        "the committed answer is not sent again: {:?}",
        discord.contents()
    );
    let snapshot = crate::services::discord::mailbox_snapshot(
        &shared,
        poise::serenity_prelude::ChannelId::new(channel),
    )
    .await;
    assert!(
        snapshot.cancel_token.is_none(),
        "recovery starts no provider turn"
    );
    let side_effects: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM message_outbox), (SELECT COUNT(*) FROM intake_outbox)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        side_effects,
        (0, 0),
        "no outbox body and no replayed intake"
    );
    let channel_session = shared
        .core
        .lock()
        .await
        .sessions
        .get(&poise::serenity_prelude::ChannelId::new(channel))
        .and_then(|session| session.session_id.clone());
    assert_eq!(
        channel_session, None,
        "the snapshot session never seeds the channel"
    );

    // The scheduler side relaunches nothing: the launch-committed delivery is
    // neither re-claimed nor lease-recovered.
    use crate::db::scheduled_messages as smdb;
    let reclaimed = smdb::claim_due_fires_pg(
        &pool,
        "next-boot",
        true,
        10,
        60,
        chrono::Utc::now() + chrono::Duration::hours(2),
    )
    .await
    .unwrap();
    assert!(reclaimed.is_empty());
    smdb::recover_expired_leases_pg(&pool).await.unwrap();
    let deliveries = smdb::list_deliveries_pg(&pool, &launched.message_id, 10, None)
        .await
        .unwrap();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].status, "running");
    assert!(
        crate::services::scheduled_messages::turn_completion::tests::poll_once(&pool).await,
        "the scheduler's poll settles the restored record"
    );
    let deliveries = smdb::list_deliveries_pg(&pool, &launched.message_id, 10, None)
        .await
        .unwrap();
    assert_eq!(
        (deliveries.len(), deliveries[0].status.as_str()),
        (1, "sent")
    );

    pool.close().await;
    db.drop().await;
}
