//! DL 나머지 영역(`host_defer_gate`·`agentdesk_config`·`queue_dispatch`·`tmux`·`gateway`·`session_*`·`tui_o`·`claude::herdr_turn` 등) 시험 가운데 ROOT 항목을 쓰는 것을 ROOT binary에서 돌리는 host. `#[path]` 선언만 둔다.

#[cfg(unix)]
#[path = "queue_dispatch/canary_workspace_tests.rs"]
mod canary_workspace_tests;

#[path = "mailbox_finish/closed_actor_tests.rs"]
mod mailbox_closed_actor_tests;

#[cfg(unix)]
#[path = "../claude/herdr_turn/first_input/clear_held_tests.rs"]
mod claude_herdr_first_input_clear_held;

#[cfg(unix)]
#[path = "../claude/herdr_turn/first_input/hold_tests.rs"]
mod claude_herdr_first_input_hold;

#[cfg(unix)]
#[path = "../claude/herdr_turn/first_input/unproven_tests.rs"]
mod claude_herdr_first_input_unproven;

#[cfg(unix)]
#[path = "krx_claude_tests/claude_readiness_tests.rs"]
mod claude_readiness_tests;

#[cfg(unix)]
#[path = "krx_claude_tests/herdr_first_input_tests.rs"]
mod herdr_first_input_tests;

#[path = "../tui_o/exact_pg_tests.rs"]
mod tui_o_exact_pg_tests;

#[cfg(unix)]
#[path = "tmux_restart_handoff_mailbox_tests.rs"]
mod tmux_restart_handoff_mailbox_tests;

#[path = "tui_direct_abort_marker/retirement_census_tests.rs"]
mod abort_marker_retirement_census_tests;

#[path = "../../engine/ops/timeouts_ops/key_promotion_tests.rs"]
mod timeouts_key_promotion_tests;

#[cfg(test)]
#[cfg(unix)]
mod idle_relay_drift_host_guard_tests {
    use std::time::Instant;

    use crate::services::discord::idle_relay_drift::{
        DRIFT_TEST_LOCK, attempt_drift_repair, note_pending_emission_count,
        take_pending_emission_count, try_begin_repair,
    };
    use crate::services::provider::ProviderKind;

    // A dead pane's pending emissions count as lost only for a session the host guard
    // admits; a kept one is neither probed, repaired nor counted.
    #[cfg(unix)]
    #[tokio::test]
    async fn drift_repair_counts_loss_only_for_what_the_host_guard_admits_pg() {
        use crate::services::discord::host_defer_gate::tests::{Case, ScriptedTmux};
        use crate::services::discord::host_teardown_fixture_test_host::shared_on;
        use crate::services::discord::host_teardown_gate::test_support::channel_key;
        let _root = crate::config::TestRuntimeRootGuard::new();
        let _drift = DRIFT_TEST_LOCK.lock().await;
        let tmux = ScriptedTmux::install();
        let (db, pool) = crate::services::discord::host_defer_gate::tests::postgres().await;
        let shared = shared_on(&pool).await;
        let repair = |name: String, channel: u64| {
            let shared = shared.clone();
            async move {
                crate::services::tui_prompt_dedupe::register_tmux_channel(&name, channel);
                note_pending_emission_count(&name, &ProviderKind::Claude, Some(channel), 3);
                let guard = try_begin_repair(&name, Instant::now()).expect("first attempt");
                attempt_drift_repair(&shared, ProviderKind::Claude, &name, guard).await;
                take_pending_emission_count(&name)
            }
        };
        let channel_of = |n: usize| 1_479_671_301_387_063_000 + n as u64;
        for (n, case) in Case::ALL.into_iter().enumerate() {
            let name = format!("AgentDesk-claude-p4c1-drift-{n}");
            let key = channel_key(&shared, &name);
            case.seed(&pool, &key, &name, channel_of(n)).await;
            let kept = repair(name, channel_of(n)).await;
            assert_eq!(kept, if case.admitted() { 0 } else { 3 }, "{case:?}");
            let probed = tmux
                .take_calls()
                .iter()
                .any(|c| c.starts_with("has-session"));
            assert_eq!(
                probed,
                case.admitted(),
                "{case:?}: probed only once admitted"
            );
        }

        let legacy = Case::Stored(
            crate::services::discord::host_teardown_gate::test_support::Stored::Legacy,
        );
        let [probe_error, unread] =
            ["probe-error", "unread"].map(|tag| format!("AgentDesk-claude-p4c1-drift-{tag}"));
        for (name, n) in [(&probe_error, 80), (&unread, 81)] {
            let key = channel_key(&shared, name);
            legacy.seed(&pool, &key, name, channel_of(n)).await;
        }
        tmux.fail_probes(true);
        let kept = repair(probe_error, channel_of(80)).await;
        assert_eq!(kept, 3, "a failed probe is not death");
        tmux.fail_probes(false);
        pool.close().await;
        assert_eq!(
            repair(unread, channel_of(81)).await,
            3,
            "a failed row read defers"
        );
        db.drop().await;
    }
}

#[cfg(test)]
mod receipt_settle_boot_tests {
    // Boot settles the rows an earlier boot left marked or removed without an ending.
    use crate::db::turns::TerminalOutcome;
    use crate::services::discord::inflight::{self, InflightTurnState, TerminalReceiptStamp};
    use crate::services::discord::receipt_settle::record;
    use crate::services::provider::ProviderKind;
    use sqlx::PgPool;

    const ORIGIN: &str = "G-settle-origin";

    fn row(provider: &ProviderKind, channel: u64, origin: Option<&str>) -> InflightTurnState {
        let mut row = InflightTurnState::new(
            provider.clone(),
            channel,
            None,
            7,
            channel + 100,
            8,
            "settle prompt".into(),
            None,
            None,
            None,
            None,
            0,
        );
        row.turn_nonce = Some(format!("nonce-{channel}"));
        row.input_origin_ids = origin.map(str::to_string).into_iter().collect();
        row
    }

    async fn receipt(pool: &PgPool, row: &InflightTurnState) -> Option<(Vec<String>, String)> {
        sqlx::query_as(
            "SELECT consumed_origin_ids, terminal_outcome FROM turns
         WHERE turn_id = $1 AND terminal_outcome IS NOT NULL",
        )
        .bind(format!("discord:{}:{}", row.channel_id, row.user_msg_id))
        .fetch_optional(pool)
        .await
        .unwrap()
    }

    fn on_disk(provider: &ProviderKind, row: &InflightTurnState) -> Option<InflightTurnState> {
        inflight::load_inflight_state_read_only(provider, row.channel_id)
    }

    /// Boot records a marked row with its own mark, an evicted origin row as failed, and a row restore
    /// removed without an ending as failed after the restore, unless an earlier receipt exists.
    #[tokio::test(flavor = "current_thread")]
    async fn a_boot_records_marked_and_silently_removed_rows_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared =
            crate::services::discord::host_teardown_fixture_test_host::shared_on(&pool).await;
        let provider = ProviderKind::Claude;

        let mut marked = row(&provider, 7_340_941, Some(ORIGIN));
        let marked_at = chrono::Utc::now() - chrono::Duration::minutes(5);
        marked.terminal_receipt = Some(TerminalReceiptStamp {
            outcome: TerminalOutcome::Cancelled,
            confirmed_at: marked_at,
        });
        let mut stale = row(&provider, 7_340_942, Some(ORIGIN));
        stale.restart_generation = Some(shared.restart.current_generation.saturating_sub(1).max(1));
        let mut unknown = row(&provider, 7_340_943, Some(ORIGIN));
        unknown.version = inflight::inflight_state_version() + 1;
        unknown.runtime_kind = None;
        let mut answered = row(&provider, 7_340_944, Some(ORIGIN));
        answered.version = unknown.version;
        answered.runtime_kind = None;
        for state in [&marked, &stale, &unknown, &answered] {
            inflight::save_inflight_state(state).unwrap();
        }
        record(
            Some(&pool),
            &answered,
            TerminalOutcome::Completed,
            chrono::Utc::now(),
        )
        .await;
        let current = shared
            .restart
            .current_generation
            .max(stale.restart_generation.unwrap() + 1);
        inflight::invalidate_stale_generation(&provider, current);
        assert!(
            on_disk(&provider, &stale)
                .unwrap()
                .terminal_receipt
                .is_some()
        );

        let discord =
            crate::services::discord::recovery_engine::o_cut_recorder::start(marked.channel_id)
                .await;
        crate::services::discord::recovery_engine::restore_inflight_turns(
            &discord.http,
            &shared,
            &provider,
        )
        .await;

        let at: Option<chrono::DateTime<chrono::Utc>> =
            sqlx::query_scalar("SELECT terminal_confirmed_at FROM turns WHERE turn_id = $1")
                .bind(format!(
                    "discord:{}:{}",
                    marked.channel_id, marked.user_msg_id
                ))
                .fetch_optional(&pool)
                .await
                .unwrap()
                .flatten();
        assert_eq!(
            at.map(|at| at.timestamp_micros()),
            Some(marked_at.timestamp_micros())
        );
        for (state, outcome) in [
            (&marked, "cancelled"),
            (&stale, "failed"),
            (&unknown, "failed"),
            (&answered, "completed"),
        ] {
            assert_eq!(
                receipt(&pool, state).await,
                Some((vec![ORIGIN.to_string()], outcome.to_string())),
                "channel {}",
                state.channel_id
            );
            assert!(
                on_disk(&provider, state).is_none(),
                "channel {}",
                state.channel_id
            );
        }
        assert!(
            discord.contents().is_empty(),
            "no settled row was revived or relayed"
        );
        pool.close().await;
        db.drop().await;
    }
}

#[cfg(test)]
mod scheduled_turn_restart_tests {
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
        use crate::services::discord::host_teardown_gate::test_support::{
            Stored, channel_key, seed,
        };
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
        let _presence =
            InjectedPresenceGuard::set(HostSessionRef::tmux(&name), HostPresence::Present);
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
        assert!(
            crate::services::discord::inflight::load_inflight_state(&provider, channel).is_none()
        );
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
}

#[path = "tui_direct_pending_start/retirement_recheck_tests.rs"]
mod retirement_recheck_tests;

#[cfg(unix)]
#[path = "../tui_o/writer/executed_resume_tests.rs"]
mod tui_o_executed_resume_tests;

#[path = "../tui_prompt_dedupe/runtime_binding/codex_verified_tests.rs"]
mod codex_verified_tests;

#[cfg(test)]
mod o_recovery_cut_tests {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::discord::inflight;
    use crate::services::discord::recovery_engine::o_cut_recorder::start;
    use crate::services::discord::turn_finalizer::test_support::with_isolated_runtime_root;
    use crate::services::provider::ProviderKind;
    use crate::services::tui_o::cutover::test_override::force_channels;
    use poise::serenity_prelude as serenity;
    use std::sync::Arc;

    const BODY: &str = "ADK-A14B-recovered-body";

    /// Contract: a restart posts a routine's stored body once, on a thread O adopted too, and its run
    /// never succeeds by that. The post says it was cut, and no completion evidence is written.
    #[tokio::test(flavor = "current_thread")]
    async fn routine_process_restored_body_posts_on_an_adopted_thread_pg() {
        use crate::services::discord::health::routine_ports::build_routine_agent_executor;
        use crate::services::discord::recovery_engine::restore_inflight::restore_inflight_turns;
        use crate::services::routines::{NewRoutine, RoutineStore};
        use crate::services::tui_o::channel_policy::Adoption;
        use crate::services::tui_o::cutover::{
            boot_snapshot, install_channel_lookup, record_thread_child,
            test_override::force_channel_lookups,
        };

        with_isolated_runtime_root(|| async move {
            const PARENT: u64 = 8_372_621;
            const CHILD: u64 = 8_372_622;
            let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
                "i8372_restored",
                "routine process restored delivery",
            )
            .await;
            let pool = db.connect_and_migrate().await;
            let shared = crate::services::discord::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
            let recorder = start(CHILD).await;
            let mut state = inflight::InflightTurnState::new(
                ProviderKind::Claude,
                CHILD,
                None,
                7,
                CHILD + 1,
                0,
                "prompt".into(),
                None,
                None,
                None,
                None,
                64,
            );
            state.full_response = BODY.into();
            state.runtime_kind = Some(RuntimeHandoffKind::ProcessBackend);
            state.turn_nonce = Some("restored".into());
            state.born_generation = 41;
            inflight::save_inflight_state(&state).unwrap();
            let root = inflight::inflight_runtime_root().unwrap();
            let path = inflight::inflight_state_path(&root, &ProviderKind::Claude, CHILD);
            let mut wire = serde_json::to_value(&state).unwrap();
            wire["routine_presentation"] = serde_json::json!({"isolation": "per_run",
                "process_thread": {"parent_channel_id": PARENT, "channel_id": CHILD,
                    "provider": "claude", "turn_nonce": "restored"}});
            std::fs::write(&path, serde_json::to_vec(&wire).unwrap()).unwrap();

            let store = RoutineStore::new_with_timezone_and_checkpoint_limit(
                Arc::new(pool.clone()),
                "UTC",
                1024,
            );
            let routine = NewRoutine {
                agent_id: None,
                fallback_agent_id: None,
                max_retries: None,
                script_ref: "fixture".into(),
                name: "fixture".into(),
                status: None,
                execution_strategy: "fresh".into(),
                schedule: None,
                next_due_at: None,
                checkpoint: None,
                discord_thread_id: None,
                timeout_secs: None,
            };
            let routine = store.attach_routine(routine).await.unwrap();
            let run = store.claim_run_now(&routine.id).await.unwrap().unwrap();
            let turn = format!("discord:{CHILD}:{}", state.user_msg_id);
            let thread = CHILD.to_string();
            let launched = serde_json::json!({"channel_id": thread, "discord_thread_id": thread});
            let started = store.mark_agent_turn_started(
                &run.run_id,
                &turn,
                Some(launched),
                "fixture",
                "fresh",
            );
            assert!(started.await.unwrap());

            let thread: serenity::GuildChannel = serde_json::from_value(serde_json::json!({
                "id": CHILD.to_string(), "parent_id": PARENT.to_string(),
                "type": 11, "name": "routine results",
            }))
            .unwrap();
            let _lookups = force_channel_lookups();
            let found = thread.clone();
            install_channel_lookup(
                "claude",
                Arc::new(move |_| {
                    let found = found.clone();
                    Box::pin(async move { Ok(Some(found)) })
                }),
            );
            let _boot = force_channels(&[(PARENT, RuntimeHandoffKind::ClaudeTui)]);
            assert!(record_thread_child(&thread, false));
            let child = || boot_snapshot().unwrap().child(CHILD).unwrap().unwrap();
            assert!(child().candidate.confirm_store_for_test());

            // Stands in for the delivery worker while the restore waits for its post to show.
            let worker = async {
                let sent = "UPDATE message_outbox SET status='sent', sent_at=NOW()
                            WHERE status='pending' AND source='headless_turn'";
                loop {
                    sqlx::query(sent).execute(&pool).await.unwrap();
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            };
            tokio::select! {
                _ = restore_inflight_turns(&recorder.http, &shared, &ProviderKind::Claude) => {},
                _ = worker => unreachable!(),
            }

            let posts: Vec<(String, String)> =
                sqlx::query_as("SELECT target, content FROM message_outbox")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            assert_eq!(posts.len(), 1, "{posts:?}");
            assert_eq!(posts[0].0, format!("channel:{CHILD}"));
            assert!(posts[0].1.contains(BODY), "{posts:?}");
            let direct = recorder.contents();
            assert!(direct.iter().all(|text| !text.contains(BODY)), "{direct:?}");
            assert!(inflight::load_inflight_state(&ProviderKind::Claude, CHILD).is_none());
            assert_eq!(child().candidate.peek(), Adoption::Committed);

            let polled = build_routine_agent_executor(Arc::new(pool.clone()), None, 1800)
                .poll_agent_runs(&store, 10, false)
                .await
                .unwrap();
            assert!(polled.is_empty(), "{polled:?}");
            let (status, transcripts): (String, i64) = sqlx::query_as(
                "SELECT status, (SELECT COUNT(*) FROM session_transcripts) FROM routine_runs
                 WHERE id = $1",
            )
            .bind(&run.run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!((status.as_str(), transcripts), ("running", 0));
            db.drop().await;
        })
        .await;
    }
}
