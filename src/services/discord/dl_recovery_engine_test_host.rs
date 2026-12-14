//! DL `recovery_engine`·`inflight`·`outbound`·placeholder 시험 가운데 ROOT 항목을 쓰는 것을 ROOT binary에서 돌리는 host. `#[path]` 선언만 둔다.

#[path = "recovery_engine/manual_rebind/adoption_notice_pg_tests.rs"]
mod adoption_notice_pg_tests;

#[cfg(unix)]
#[path = "recovery_engine/herdr_row_end_rig_tests.rs"]
mod herdr_row_end_rig_tests;

#[path = "placeholder_sweeper/retirement_tests.rs"]
mod placeholder_retirement_tests;

#[cfg(unix)]
#[path = "recovery_engine/producer_resume/entry_tests.rs"]
mod producer_resume_entry_tests;

#[path = "outbound/turn_output_controller/raw_request_tests.rs"]
mod raw_request_tests;

#[path = "outbound/confirmation/terminal_notice_tests.rs"]
mod terminal_notice_tests;

#[path = "placeholder_controller/queued_card_gate/tests.rs"]
mod queued_card_gate_tests;

#[path = "placeholder_controller/queued_card_gate/unanswered_tests.rs"]
mod queued_card_gate_unanswered_tests;

#[path = "recovery_engine/routing_orphan_tests.rs"]
mod routing_orphan_tests;

mod body_restore_tests {
    use crate::services::discord::host_teardown_fixture_test_host::shared_on;
    use crate::services::discord::host_teardown_gate::test_support::{Stored, channel_key, seed};
    use crate::services::discord::inflight;
    use crate::services::discord::outbound::restart_report_types::RestartReportContext;
    use crate::services::discord::recovery_engine::o_cut_recorder;
    use crate::services::discord::recovery_engine::restore_inflight::restore_inflight_turns;
    use crate::services::discord::restart_report;
    use crate::services::provider::ProviderKind;
    use crate::services::session_host::test_support::{
        InjectedLivenessGuard, InjectedPresenceGuard,
    };
    use crate::services::session_host::{HostLiveness, HostPresence, HostSessionRef};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum BodyPath {
        CompletedDuringDowntime,
        OutputTerminalSuccess,
    }

    #[tokio::test]
    async fn an_answerless_recovered_turn_records_empty_before_its_row_goes_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared = shared_on(&pool).await;
        let provider = ProviderKind::Claude;
        let transcripts = tempfile::tempdir().unwrap();
        let mut probes = Vec::new();
        let mut cases = Vec::new();
        for (n, path) in [
            BodyPath::CompletedDuringDowntime,
            BodyPath::OutputTerminalSuccess,
        ]
        .into_iter()
        .enumerate()
        {
            let channel = 1_479_742_100_000_000_010 + n as u64;
            let name = provider.build_tmux_session_name(&format!("i7340-empty-{n}"));
            seed(
                &pool,
                &channel_key(&shared, &name),
                &name,
                channel,
                Stored::Legacy,
            )
            .await;
            let session = HostSessionRef::tmux(&name);
            probes.push((
                InjectedLivenessGuard::set(session, HostLiveness::DeadOrAbsent),
                InjectedPresenceGuard::set(session, HostPresence::Missing),
            ));
            let output = transcripts.path().join(format!("{n}.jsonl"));
            let result = serde_json::json!({"type": "result", "subtype": "success", "result": ""});
            std::fs::write(&output, format!("{result}\n")).unwrap();
            let mut state = inflight::InflightTurnState::new(
                provider.clone(),
                channel,
                None,
                7,
                channel + 1,
                channel + 2,
                "prompt".into(),
                Some("empty-provider-session".into()),
                Some(name),
                Some(output.display().to_string()),
                None,
                0,
            );
            state.born_generation = 0;
            state.turn_start_offset = Some(0);
            state.input_origin_ids = vec![format!("G-empty-{n}")];
            if path == BodyPath::CompletedDuringDowntime {
                let context =
                    RestartReportContext::from_bridge(provider.clone(), channel, None, None);
                restart_report::announce_restart(&context).expect("restart report");
            }
            inflight::save_inflight_state_create_new(&state).unwrap();
            cases.push((path, state));
        }
        let discord = o_cut_recorder::start(cases[0].1.channel_id).await;

        restore_inflight_turns(&discord.http, &shared, &provider).await;

        for (path, state) in &cases {
            assert!(
                inflight::load_inflight_state(&provider, state.channel_id).is_none(),
                "{path:?} dropped its row"
            );
            let receipt: Option<(Vec<String>, String)> = sqlx::query_as(
                "SELECT consumed_origin_ids, terminal_outcome FROM turns
             WHERE turn_id = $1 AND terminal_outcome IS NOT NULL",
            )
            .bind(format!(
                "discord:{}:{}",
                state.channel_id, state.user_msg_id
            ))
            .fetch_optional(&pool)
            .await
            .unwrap();
            let empty = (state.input_origin_ids.clone(), "empty".to_string());
            assert_eq!(receipt, Some(empty), "{path:?}");
        }
        drop(probes);
        pool.close().await;
        db.drop().await;
    }
}

#[cfg(unix)]
#[path = "recovery_engine/herdr_reader_tests.rs"]
mod herdr_reader_tests;

#[cfg(test)]
mod rebind_reap_host_guard_tests {
    use crate::services::discord::inflight::rebind_reap::sweep_reap_dead_watcher_rebind_origin;
    use crate::services::discord::inflight::{
        InflightTurnState, RelayOwnerKind, TurnSource, inflight_runtime_root, load_inflight_state,
        save_inflight_state_in_root,
    };
    use crate::services::provider::ProviderKind;

    // row, or no row with no other-host trace, loses its orphan; a failed pane probe keeps it.
    #[tokio::test]
    async fn dead_watcher_rebind_reap_unlinks_only_a_row_the_host_guard_admits_pg() {
        use crate::services::discord::host_teardown_fixture_test_host::shared_on;
        use crate::services::discord::host_teardown_gate::test_support::{
            Stored, channel_key, seed,
        };
        use crate::services::session_host::test_support::InjectedLivenessGuard;
        use crate::services::session_host::{HostLiveness, HostSessionRef};
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared = shared_on(&pool).await;
        let provider = ProviderKind::Claude;
        let probe_error = (Stored::Legacy, HostLiveness::ProbeError);
        let cases = Stored::ALL
            .into_iter()
            .map(|stored| (stored, HostLiveness::DeadOrAbsent))
            .chain([probe_error]);
        for (n, (stored, pane)) in cases.enumerate() {
            let channel = 1_479_671_301_387_080_000 + n as u64;
            let name = provider.build_tmux_session_name(&format!("p4b1-reap-{n}"));
            seed(&pool, &channel_key(&shared, &name), &name, channel, stored).await;
            let _pane = InjectedLivenessGuard::set(HostSessionRef::tmux(&name), pane);
            let mut row = InflightTurnState::new(
                provider.clone(),
                channel,
                None,
                0,
                0,
                0,
                String::new(),
                None,
                Some(name.clone()),
                None,
                None,
                0,
            );
            row.rebind_origin = true;
            row.turn_source = TurnSource::ExternalAdopted;
            row.set_relay_owner_kind(RelayOwnerKind::Watcher);
            row.turn_start_offset = Some(0);
            row.rebind_origin_birth_generation = Some(1);
            let root = inflight_runtime_root().expect("runtime root");
            save_inflight_state_in_root(&root, &row).expect("persist the orphan");

            let reaped =
                sweep_reap_dead_watcher_rebind_origin(&shared, &provider, &row, 0, 2).await;
            let admitted = pane == HostLiveness::DeadOrAbsent
                && matches!(stored, Stored::Legacy | Stored::Missing);
            let label = format!("{stored:?} {pane:?}");
            assert_eq!(reaped, admitted, "{label}");
            let left = load_inflight_state(&provider, channel).is_some();
            assert_eq!(left, !admitted, "{label}");
        }
        pool.close().await;
        db.drop().await;
    }
}

#[cfg(test)]
mod abandon_guard_mailbox_tests {
    use poise::serenity_prelude as serenity;

    use crate::services::discord::inflight::{InflightTurnState, RelayOwnerKind};
    use crate::services::discord::placeholder_sweeper::abandon_guard::{
        AbandonedCleanupEvidence, AbandonedTmuxCleanupDecision, finalize_abandoned_mailbox,
        finalize_owner_dead_cleanup_if_same_turn,
    };
    use crate::services::discord::turn_completion_events::subscribe_turn_completion_events;
    use crate::services::discord::turn_finalizer::{CompletionAdmissionPlan, TurnKey};
    use crate::services::provider::{CancelToken, ProviderKind};

    fn sweep_state() -> InflightTurnState {
        InflightTurnState::new(
            ProviderKind::Claude,
            4242,
            None,
            7,
            9101,
            9102,
            "prompt".to_string(),
            Some("session".to_string()),
            Some("AgentDesk-claude-adk".to_string()),
            Some("/tmp/recovery.jsonl".to_string()),
            None,
            0,
        )
    }

    #[tokio::test(flavor = "current_thread")]
    async fn destructive_finalize_records_only_mailbox_edge_for_strict_plan_4888_pg() {
        use crate::services::discord::host_teardown_fixture_test_host::shared_on;
        use crate::services::discord::host_teardown_gate::test_support::{
            Stored, channel_key, seed,
        };
        use crate::services::session_host::test_support::InjectedLivenessGuard;
        use crate::services::session_host::{HostLiveness, HostSessionRef};
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let root = tempfile::tempdir().expect("runtime root");
        let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        let shared = shared_on(&pool).await;
        let provider = ProviderKind::Claude;
        let state = sweep_state();
        // A found legacy row whose pane tmux confirms dead: the owner-death cleanup is admitted.
        let name = state.tmux_session_name.clone().expect("tmux name");
        let key = channel_key(&shared, &name);
        seed(&pool, &key, &name, state.channel_id, Stored::Legacy).await;
        let dead = HostLiveness::DeadOrAbsent;
        let _pane = InjectedLivenessGuard::set(HostSessionRef::tmux(&name), dead);
        let channel_id = serenity::ChannelId::new(state.channel_id);
        let turn_id = state.effective_finalizer_turn_id();
        let key = TurnKey::new(channel_id, turn_id, shared.restart.current_generation)
            .with_episode_nonce(state.turn_nonce.as_deref());
        shared
            .turn_finalizer
            .register_start_with_completion_admission(
                key,
                provider.clone(),
                RelayOwnerKind::Watcher,
                CompletionAdmissionPlan::AfterTerminalProjectionAndDispositionSettled,
                &shared,
            );
        let token = std::sync::Arc::new(CancelToken::from_persisted_turn_nonce(
            state.turn_nonce.clone(),
        ));
        shared
            .mailbox(channel_id)
            .restore_active_turn(
                token,
                serenity::UserId::new(state.request_owner_user_id),
                serenity::MessageId::new(state.user_msg_id),
            )
            .await;
        let mut events = subscribe_turn_completion_events(&shared);
        let sweep_started_before = std::time::Instant::now();

        let outcome = finalize_abandoned_mailbox(
            &shared,
            &provider,
            &state,
            sweep_started_before,
            AbandonedCleanupEvidence::OwnerDeath,
        )
        .await;
        assert_eq!(outcome.decision, AbandonedTmuxCleanupDecision::Kill);
        let _ = shared
            .turn_finalizer
            .has_live_watcher_pending(channel_id, shared.restart.current_generation)
            .await;

        assert!(
            events.try_recv().is_err(),
            "the sweeper owns mailbox release, not strict projection or retry disposition"
        );
        shared
            .turn_finalizer
            .note_terminal_projection_settled(key, true, shared.clone());
        shared
            .turn_finalizer
            .note_terminal_disposition_settled(key, true, shared.clone());
        let _ = shared
            .turn_finalizer
            .has_live_watcher_pending(channel_id, shared.restart.current_generation)
            .await;
        let eligible = events
            .try_recv()
            .expect("explicit strict producer edges must release admission");
        assert!(eligible.queue_is_eligible());
        assert_eq!(eligible.turn_id, Some(turn_id));
        assert!(events.try_recv().is_err(), "admission must publish once");
        pool.close().await;
        db.drop().await;
    }

    // The owner-death cleanup reads the stored rows before it finishes the mailbox or deletes
    // the row: only a found legacy row, or no row with no other-host trace, loses its turn.
    #[tokio::test]
    async fn owner_death_cleanup_runs_only_after_the_host_guard_admits_a_dead_pane_pg() {
        use crate::services::discord::host_teardown_fixture_test_host::shared_on;
        use crate::services::discord::host_teardown_gate::test_support::{
            Stored, busy_turn, channel_key, seed, turn_kept,
        };
        use crate::services::session_host::test_support::InjectedLivenessGuard;
        use crate::services::session_host::{HostLiveness, HostSessionRef};
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared = shared_on(&pool).await;
        let provider = ProviderKind::Claude;
        let probe_error = (Stored::Legacy, HostLiveness::ProbeError);
        let cases = Stored::ALL
            .into_iter()
            .map(|stored| (stored, HostLiveness::DeadOrAbsent))
            .chain([probe_error]);
        for (n, (stored, pane)) in cases.enumerate() {
            let channel = serenity::ChannelId::new(1_479_671_301_387_090_000 + n as u64);
            let name = provider.build_tmux_session_name(&format!("p4b1-abandon-{n}"));
            seed(
                &pool,
                &channel_key(&shared, &name),
                &name,
                channel.get(),
                stored,
            )
            .await;
            let _pane = InjectedLivenessGuard::set(HostSessionRef::tmux(&name), pane);
            let token = busy_turn(&shared, channel, &name).await;
            let state =
                crate::services::discord::inflight::load_inflight_state(&provider, channel.get())
                    .expect("seeded row");

            let before = std::time::Instant::now();
            let deleted = finalize_owner_dead_cleanup_if_same_turn(
                &shared, &provider, &state, 0, before, false,
            )
            .await;
            let admitted = pane == HostLiveness::DeadOrAbsent
                && matches!(stored, Stored::Legacy | Stored::Missing);
            let label = format!("{stored:?} {pane:?}");
            assert_eq!(deleted, admitted, "{label}");
            assert_eq!(
                turn_kept(&shared, channel, &token).await,
                !admitted,
                "{label}"
            );
        }
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn s3act_b3b_placeholder_stops_before_mailbox_finish_pg() {
        #[cfg(unix)]
        crate::services::provider::cancel_token_claude_interrupt::HERDR_SETTLEMENT_OVERRIDE
            .set(false);
        use crate::services::discord::host_teardown_fixture_test_host::shared_on;
        use crate::services::discord::host_teardown_gate::test_support::{busy_turn, turn_kept};
        use std::sync::atomic::Ordering;
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared = shared_on(&pool).await;
        let provider = ProviderKind::Claude;
        for protected in [true, false] {
            let channel =
                serenity::ChannelId::new(1_479_671_301_387_270_000 + u64::from(protected));
            let name = provider.build_tmux_session_name("b3b2-placeholder");
            let token = busy_turn(&shared, channel, &name).await;
            shared.restart.global_active.store(1, Ordering::Relaxed);
            let path = crate::services::discord::inflight::inflight_state_path(
                &crate::services::discord::inflight::inflight_runtime_root().unwrap(),
                &provider,
                channel.get(),
            );
            let mut raw: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            raw["turn_nonce"] = serde_json::to_value(token.turn_nonce()).unwrap();
            if protected {
                raw["herdr_before_start_stop"] = serde_json::Value::Null;
            }
            let before = serde_json::to_vec_pretty(&raw).unwrap();
            std::fs::write(&path, &before).unwrap();
            let state = serde_json::from_value(raw).unwrap();
            let mut rx = subscribe_turn_completion_events(shared.as_ref());
            let result = finalize_abandoned_mailbox(
                &shared,
                &provider,
                &state,
                std::time::Instant::now(),
                AbandonedCleanupEvidence::TerminalDelivered,
            )
            .await;
            assert_eq!(result.state_delete_authorized, !protected);
            if protected {
                assert!(turn_kept(&shared, channel, &token).await);
                assert_eq!(std::fs::read(path).unwrap(), before);
                assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);
                assert!(rx.try_recv().is_err());
            } else {
                assert!(!turn_kept(&shared, channel, &token).await);
                assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
            }
        }
        pool.close().await;
    }
}

#[cfg(test)]
#[cfg(unix)]
mod kickoff_host_guard_tests {
    use std::sync::Arc;

    use poise::serenity_prelude as serenity;

    use crate::services::discord::inflight;
use crate::services::discord::recovery_engine::restore_inflight::kickoff_identity::{
    dispose_ownerless_row, ownerless_pane_dead_admitted,
};
use crate::services::discord::recovery_engine::restore_inflight::ready_without_output_fixture_tests::recovery_state;
use crate::services::provider::ProviderKind;

    fn reacquired_row(channel: u64) -> inflight::InflightTurnState {
        crate::services::discord::tmux::tmux_watcher::liveness::build_watcher_reacquire_inflight_state(
        recovery_state(ProviderKind::Claude, channel),
    )
    }

    // An ownerless row is disposed only when tmux confirms its pane dead and the host guard admits
    // the stored rows; a failed probe or a refused host keeps the row and its attempt count.
    #[tokio::test]
    async fn ownerless_dead_pane_needs_the_host_guard_before_any_notice_pg() {
        use crate::services::discord::host_teardown_fixture_test_host::shared_on;
        use crate::services::discord::host_teardown_gate::test_support::{
            Stored, channel_key, seed,
        };
        use crate::services::session_host::test_support::InjectedLivenessGuard;
        use crate::services::session_host::{HostLiveness, HostSessionRef};
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared = shared_on(&pool).await;
        let http = Arc::new(serenity::Http::new("Bot test-token"));
        let provider = ProviderKind::Claude;
        let probe_error = (Stored::Legacy, HostLiveness::ProbeError);
        let cases = Stored::ALL
            .into_iter()
            .map(|stored| (stored, HostLiveness::DeadOrAbsent))
            .chain([probe_error]);
        for (n, (stored, pane)) in cases.enumerate() {
            let channel = 1_479_671_301_387_100_000 + n as u64;
            let state = reacquired_row(channel);
            let name = state.tmux_session_name.clone().expect("tmux name");
            seed(&pool, &channel_key(&shared, &name), &name, channel, stored).await;
            let _pane = InjectedLivenessGuard::set(HostSessionRef::tmux(&name), pane);
            inflight::save_inflight_state(&state).expect("persist ownerless row");
            let state = inflight::load_inflight_state(&provider, channel).expect("persisted row");

            let admitted = pane == HostLiveness::DeadOrAbsent
                && matches!(stored, Stored::Legacy | Stored::Missing);
            let label = format!("{stored:?} {pane:?}");
            let dead = ownerless_pane_dead_admitted(&shared, &provider, &state, &name).await;
            assert_eq!(dead, admitted, "{label}");
            if admitted {
                continue;
            }
            // Refused rows return before any Discord call, so the dummy client is never used.
            dispose_ownerless_row(&http, &shared, &provider, &state, &name, "/nonexistent").await;
            let row = inflight::load_inflight_state(&provider, channel).expect("row kept");
            assert_eq!(
                row.recovery_relay_attempts, state.recovery_relay_attempts,
                "{label}"
            );
        }
        pool.close().await;
        db.drop().await;
    }
}

#[cfg(test)]
#[cfg(unix)]
mod custody_notice_drain_tests {
    // Custody notices drained by the real outbox worker.

    use std::fs;
    use std::sync::Arc;
    use std::time::Duration;

    use crate::services::discord::inflight::removal::boot_custody::preserve_before_boot_reap;
    use crate::services::discord::inflight::removal::custody_notice::{
        BEFORE_BOOT_CUSTODY_RETRY, BootCustodyRetryPause, enqueue_custody_notices, notices,
        retention, spawn_boot_custody_notice,
    };
    use crate::services::discord::inflight::removal::custody_notice_test_support::{
        NativeOutcome, custody, episode_dirs, finish, harness, native_attempt, rows,
        seed_legacy_notice, snapshot, tui_direct,
    };
    use crate::services::discord::inflight::stale_read_test_support::{CLAUDE, row};

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn legacy_pending_native_only_notice_is_not_delivered_pg() {
        use crate::db::turns::TerminalOutcome;
        use crate::server::outbox_worker::{drain_message_outbox_once, origin_fixture::Discord};
        use crate::services::discord::receipt_settle;

        let (env, db, pool) = harness("legacy native-only notice")
            .await
            .expect("mandatory PostgreSQL fixture");
        let (mock, channel) = (Discord::new().await, 72_280_700);
        let runtime = env.dir().with_file_name("");
        let custody = custody(&env);
        let mut output = tui_direct(&env, channel, true);
        output.user_msg_id += 1;
        env.seed(&output, 0);
        preserve_before_boot_reap(&env.dir(), &CLAUDE);
        let [good] = notices(&custody, &CLAUDE).try_into().unwrap();
        let control = runtime.join("output-fixture");
        fs::rename(&good.dir, &control).unwrap();
        native_attempt(&runtime, channel, "original", NativeOutcome::Unsettled);
        assert!(
            receipt_settle::record(
                Some(&pool),
                &row(channel, None),
                TerminalOutcome::Completed,
                chrono::Utc::now(),
            )
            .await
        );
        let [bad] = notices(&custody, &CLAUDE).try_into().unwrap();
        let legacy = "⚠️ 재시작으로 이 턴 출력 일부가 전달되지 않았을 수 있음.\nfixture stale";
        let mut ids = vec![
            seed_legacy_notice(&pool, &bad, legacy).await,
            seed_legacy_notice(&pool, &good, &good.text).await,
        ];
        let before = snapshot(&custody);
        assert_eq!(
            enqueue_custody_notices(&custody, &CLAUDE, Some(&pool)).await,
            0
        );
        let statuses_before_drain: Vec<String> =
            sqlx::query_scalar("SELECT status FROM message_outbox WHERE id = ANY($1) ORDER BY id")
                .bind(&ids)
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(snapshot(&custody), before);
        fs::rename(&control, &good.dir).unwrap();
        // A worker can claim a stale row before another boot sweep sees it.
        ids.push(seed_legacy_notice(&pool, &bad, legacy).await);
        drain_message_outbox_once(
            &Arc::new(pool.clone()),
            &mock.registry().await,
            "custody-fixture",
        )
        .await;
        let posts = mock.posts();
        let statuses_after_drain: Vec<String> =
            sqlx::query_scalar("SELECT status FROM message_outbox WHERE id = ANY($1) ORDER BY id")
                .bind(&ids)
                .fetch_all(&pool)
                .await
                .unwrap();
        finish(db, pool).await;

        assert_eq!(
            posts.len(),
            1,
            "only the real output notice may POST: {posts:?}"
        );
        assert!(posts[0].1["content"].as_str().unwrap().contains(&good.text));
        assert_eq!(statuses_before_drain, ["cancelled", "pending"]);
        assert_eq!(statuses_after_drain, ["cancelled", "sent", "cancelled"]);
        assert_eq!(snapshot(&bad.dir), before);
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn legacy_custody_notice_remote_leader_cannot_bypass_validation_pg() {
        use crate::server::outbox_worker::{drain_message_outbox_once, origin_fixture::Discord};

        let legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
        let (env, db, pool) = harness("remote custody outbox leader")
            .await
            .expect("mandatory PostgreSQL fixture");
        let (mock, channel) = (Discord::new().await, 72_280_700);
        let registry = mock.registry().await;
        let runtime = env.dir().with_file_name("");
        let custody = custody(&env);
        native_attempt(&runtime, channel, "native-only", NativeOutcome::Unsettled);
        let [native_only] = notices(&custody, &CLAUDE).try_into().unwrap();
        let mut output = tui_direct(&env, channel, true);
        output.user_msg_id += 1;
        env.seed(&output, 0);
        preserve_before_boot_reap(&env.dir(), &CLAUDE);
        let actual_output = notices(&custody, &CLAUDE)
            .into_iter()
            .find(|notice| notice.session != native_only.session)
            .unwrap();
        let prior_warning =
            "⚠️ 재시작으로 이 턴 출력 일부가 전달되지 않았을 수 있음.\nfixture stale";
        let wrong = seed_legacy_notice(&pool, &native_only, prior_warning).await;
        let right = seed_legacy_notice(&pool, &actual_output, &actual_output.text).await;
        let leader = tempfile::tempdir().unwrap();
        let before = snapshot(&custody);
        let shared = Arc::new(pool.clone());
        env.with_root(leader.path(), async {
            assert!(!leader.path().join("runtime/discord_custody").exists());
            drain_message_outbox_once(&shared, &registry, "remote-before-validation").await;
        })
        .await;
        let premature = mock.posts();
        enqueue_custody_notices(&custody, &CLAUDE, Some(&pool)).await;
        env.with_root(leader.path(), async {
            drain_message_outbox_once(&shared, &registry, "remote-after-validation").await;
        })
        .await;
        let posts = mock.posts();
        let states: Vec<String> =
            sqlx::query_scalar("SELECT status FROM message_outbox WHERE id = ANY($1) ORDER BY id")
                .bind(vec![wrong, right])
                .fetch_all(&pool)
                .await
                .unwrap();
        drop(legacy);
        finish(db, pool).await;

        assert!(premature.is_empty(), "legacy rows need shared validation");
        assert_eq!(posts.len(), 1);
        assert_eq!(
            posts[0].1["content"].as_str(),
            Some(actual_output.text.as_str())
        );
        assert_eq!(states, ["cancelled", "sent"]);
        assert_eq!(snapshot(&custody), before);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn remote_drain_discards_input_notices_and_sends_ordinary_outbox_pg() {
        use crate::domain::bot_role::UtilityBotRole;
        use crate::server::outbox_worker::{drain_message_outbox_once, origin_fixture::Discord};
        use crate::services::discord::session_notice_delivery::register_test_provider;
        use crate::services::message_outbox::{OutboxMessage, enqueue_outbox_pg_returning_id};

        let (env, db, pool) = harness("remote input notices ahead of ordinary outbox")
            .await
            .expect("mandatory PostgreSQL fixture");
        let channels: Vec<_> = (72_280_700..72_280_710).collect();
        let mock = Discord::for_channels(&channels).await;
        let registry = mock.registry().await;
        let http = registry
            .utility_bot_http_clone(UtilityBotRole::Notify)
            .await
            .unwrap();
        let runtime = env.dir().with_file_name("");
        let mut providers = Vec::new();
        for channel in channels {
            providers.push(
                register_test_provider(
                    &registry,
                    CLAUDE.as_str(),
                    channel,
                    http.clone(),
                    pool.clone(),
                )
                .await,
            );
            native_attempt(
                &runtime,
                channel,
                &channel.to_string(),
                NativeOutcome::NotSent,
            );
        }
        assert_eq!(
            enqueue_custody_notices(&custody(&env), &CLAUDE, Some(&pool)).await,
            10
        );
        let ordinary_id = enqueue_outbox_pg_returning_id(
            &pool,
            OutboxMessage {
                target: "channel:72280700",
                content: "ordinary outbox message",
                bot: "notify",
                source: "system",
                reason_code: None,
                session_key: None,
            },
        )
        .await
        .unwrap()
        .unwrap();

        let remote = tempfile::tempdir().unwrap();
        let shared = Arc::new(pool.clone());
        let claimed = env
            .with_root(remote.path(), async {
                assert!(!remote.path().join("runtime/discord_custody").exists());
                let mut claimed = [0; 3];
                for count in &mut claimed {
                    *count =
                        drain_message_outbox_once(&shared, &registry, "remote-input-drain").await;
                }
                claimed
            })
            .await;
        let entries = rows(&pool).await;
        let ordinary_status: String =
            sqlx::query_scalar("SELECT status FROM message_outbox WHERE id=$1")
                .bind(ordinary_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        finish(db, pool).await;

        let posts = mock.posts();
        assert_eq!(posts.len(), 1, "only the ordinary row may POST: {posts:?}");
        assert_eq!(posts[0].1["content"], "ordinary outbox message");
        assert_eq!(claimed, [10, 1, 0]);
        assert_eq!(ordinary_status, "sent");
        assert_eq!(entries.len(), 10);
        assert!(entries.iter().all(|entry| entry.6 == "cancelled"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn local_input_notice_survives_concurrent_custody_publication_pg() {
        use crate::domain::bot_role::UtilityBotRole;
        use crate::server::outbox_worker::{drain_message_outbox_once, origin_fixture::Discord};
        use crate::services::discord::runtime_store::durable_probe::{Gate, Plan, Watch};
        use crate::services::discord::session_notice_delivery::register_test_provider;

        let (env, db, pool) = harness("input notice during local custody publication")
            .await
            .expect("mandatory PostgreSQL fixture");
        let channel = 72_280_711;
        let mock = Discord::for_channels(&[channel]).await;
        let registry = mock.registry().await;
        let http = registry
            .utility_bot_http_clone(UtilityBotRole::Notify)
            .await
            .unwrap();
        let _provider =
            register_test_provider(&registry, CLAUDE.as_str(), channel, http, pool.clone()).await;
        let runtime = env.dir().with_file_name("");
        native_attempt(&runtime, channel, "original", NativeOutcome::NotSent);
        let custody = custody(&env);
        let [input] = notices(&custody, &CLAUDE).try_into().unwrap();
        assert_eq!(
            enqueue_custody_notices(&custody, &CLAUDE, Some(&pool)).await,
            1
        );

        let manifest = input.dir.join("rev-0001/manifest.json");
        let gate = Arc::new(Gate::default());
        let _watch = Watch::new(
            &manifest,
            Plan {
                block: Some(gate.clone()),
                ..Plan::default()
            },
        );
        let writer = tokio::task::spawn_blocking(move || {
            native_attempt(&runtime, channel, "retry", NativeOutcome::NotSent);
        });
        let entered = gate.wait_entered(Duration::from_secs(10));
        let unpublished = manifest.parent().unwrap().is_dir() && !manifest.exists();
        let shared = Arc::new(pool.clone());
        let drain = drain_message_outbox_once(&shared, &registry, "local-input-drain");
        tokio::pin!(drain);
        let early = tokio::time::timeout(Duration::from_secs(2), drain.as_mut()).await;
        let paused_status: Result<String, _> = sqlx::query_scalar(
            "SELECT status FROM message_outbox WHERE source='boot_custody_notice'",
        )
        .fetch_one(&pool)
        .await;
        gate.release();
        writer.await.unwrap();
        let claimed = match early {
            Ok(claimed) => claimed,
            Err(_) => drain.await,
        };
        let entries = rows(&pool).await;
        let posts = mock.posts();
        finish(db, pool).await;

        assert!(entered && unpublished && manifest.is_file());
        assert_eq!(claimed, 1);
        let [entry] = entries.try_into().unwrap();
        assert_eq!(entry.6, "sent");
        assert_eq!(paused_status.unwrap(), "processing");
        assert_eq!(posts.len(), 1);
        let warning = input.text.lines().next().unwrap();
        assert!(posts[0].1["content"].as_str().unwrap().contains(warning));
    }

    #[cfg(unix)]
    async fn assert_remote_held_output_notice_recovers_after_boot_lock_contention(reacquire: bool) {
        use crate::server::outbox_worker::{drain_message_outbox_once, origin_fixture::Discord};
        use crate::services::message_outbox::dedupe_key_for_message;
        use crate::test_support::wait::await_within;
        use tokio::sync::{Notify, oneshot};
        use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

        struct ObserveLockWait(Arc<Notify>);

        impl<S: tracing::Subscriber> Layer<S> for ObserveLockWait {
            fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
                if event.metadata().name() == "boot_custody_lock_contended" {
                    self.0.notify_one();
                }
            }
        }

        let (env, db, pool) = harness("remote held output notice after boot contention")
            .await
            .expect("mandatory PostgreSQL fixture");
        let (mock, channel) = (Discord::new().await, 72_280_700);
        let registry = mock.registry().await;
        let custody = custody(&env);
        tui_direct(&env, channel, true);
        preserve_before_boot_reap(&env.dir(), &CLAUDE);
        let [output] = notices(&custody, &CLAUDE).try_into().unwrap();
        let before = snapshot(&custody);
        let key = dedupe_key_for_message(
            &output.target,
            &output.text,
            Some("boot_custody.notice"),
            Some(&output.session),
        )
        .unwrap();
        let id = seed_legacy_notice(&pool, &output, &output.text).await;
        let leader = tempfile::tempdir().unwrap();
        let shared = Arc::new(pool.clone());
        env.with_root(leader.path(), async {
            assert!(!leader.path().join("runtime/discord_custody").exists());
            assert_eq!(
                drain_message_outbox_once(&shared, &registry, "remote-hold-output").await,
                1
            );
        })
        .await;
        assert!(
            mock.posts().is_empty(),
            "legacy rows need shared validation"
        );
        let held: (String, bool) = sqlx::query_as(
            "SELECT status, custody_notice_validated FROM message_outbox WHERE id=$1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(held, ("held".into(), false));

        let lock = retention::lock(&custody, true).unwrap();
        let waiting_for_lock = Arc::new(Notify::new());
        let subscriber =
            tracing_subscriber::registry().with(ObserveLockWait(waiting_for_lock.clone()));
        crate::logging::test_capture::pin_callsite_interest();
        let exited_under_contention = {
            let _dispatch = tracing::subscriber::set_default(subscriber);
            let mut task = spawn_boot_custody_notice(&CLAUDE, Some(pool.clone()))
                .expect("the custody boot task starts");
            let cap = Duration::from_secs(20);
            await_within(waiting_for_lock.notified(), cap).await;

            let exited_under_contention = if reacquire {
                let (reached, at_retry) = oneshot::channel();
                let (resume, paused) = oneshot::channel();
                BEFORE_BOOT_CUSTODY_RETRY.set(Some(BootCustodyRetryPause {
                    reached,
                    resume: paused,
                }));
                drop(lock);
                await_within(at_retry, cap).await.unwrap();
                let second_lock = retention::lock(&custody, false)
                    .expect("the blocking worker released the custody lock before retrying");
                resume.send(()).unwrap();
                let exited = await_within(
                    async {
                        tokio::select! {
                            result = &mut task => {
                                result.unwrap();
                                true
                            }
                            _ = waiting_for_lock.notified() => false,
                        }
                    },
                    cap,
                )
                .await;
                drop(second_lock);
                exited
            } else {
                drop(lock);
                false
            };
            if !exited_under_contention {
                await_within(task, cap).await.unwrap();
            }
            exited_under_contention
        };
        let pending: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM message_outbox
           WHERE target=$1 AND dedupe_key=$2 AND status='pending')",
        )
        .bind(&output.target)
        .bind(&key)
        .fetch_one(&pool)
        .await
        .unwrap();
        env.with_root(
            leader.path(),
            drain_message_outbox_once(&shared, &registry, "remote-send-recovered-output"),
        )
        .await;
        let posts = mock.posts();
        let sent: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM message_outbox WHERE target=$1 AND dedupe_key=$2 AND status='sent'",
    )
    .bind(&output.target)
    .bind(&key)
    .fetch_one(&pool)
    .await
    .unwrap();
        finish(db, pool).await;

        assert_eq!(
            posts.len(),
            1,
            "the boot task must recover held output: pending before drain = {pending}, exited during second contention = {exited_under_contention}"
        );
        assert!(pending, "the exact held notice must become pending");
        assert_eq!(posts[0].1["content"].as_str(), Some(output.text.as_str()));
        assert_eq!(sent, 1);
        assert_eq!(snapshot(&custody), before);
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn remote_held_output_notice_recovers_after_boot_lock_contention_pg() {
        assert_remote_held_output_notice_recovers_after_boot_lock_contention(false).await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn remote_held_output_notice_recovers_after_repeated_boot_lock_contention_pg() {
        assert_remote_held_output_notice_recovers_after_boot_lock_contention(true).await;
    }

    #[cfg(unix)]
    async fn assert_input_notice_replaced_by_output(at_boot: bool) {
        use crate::domain::bot_role::UtilityBotRole;
        use crate::server::outbox_worker::{drain_message_outbox_once, origin_fixture::Discord};
        use crate::services::discord::session_notice_delivery::register_test_provider;

        let (env, db, pool) = harness("replace input custody notice with output")
            .await
            .expect("mandatory PostgreSQL fixture");
        let (mock, channel) = (Discord::new().await, 72_280_700);
        let registry = mock.registry().await;
        let http = registry
            .utility_bot_http_clone(UtilityBotRole::Notify)
            .await
            .unwrap();
        let _provider =
            register_test_provider(&registry, CLAUDE.as_str(), channel, http, pool.clone()).await;
        let runtime = env.dir().with_file_name("");
        let custody = custody(&env);
        native_attempt(&runtime, channel, "refused", NativeOutcome::NotSent);
        assert_eq!(
            enqueue_custody_notices(&custody, &CLAUDE, Some(&pool)).await,
            1
        );
        let old_id: i64 = sqlx::query_scalar(
            "SELECT id FROM message_outbox WHERE source='boot_custody_notice' AND status='pending'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        native_attempt(&runtime, channel, "executed", NativeOutcome::Executed);
        tui_direct(&env, channel, true);
        preserve_before_boot_reap(&env.dir(), &CLAUDE);
        assert_eq!(episode_dirs(&env).len(), 1, "retry keeps the turn identity");
        let before = snapshot(&custody);
        let shared = Arc::new(pool.clone());
        if at_boot {
            assert_eq!(
                enqueue_custody_notices(&custody, &CLAUDE, Some(&pool)).await,
                1
            );
        } else {
            assert_eq!(
                drain_message_outbox_once(&shared, &registry, "replace-before-send").await,
                1
            );
            assert!(
                mock.posts().is_empty(),
                "the claimed input notice must not POST"
            );
        }
        assert_eq!(
            drain_message_outbox_once(&shared, &registry, "send-output").await,
            1
        );
        let posts = mock.posts();
        let entries = rows(&pool).await;
        let old_state: String = sqlx::query_scalar("SELECT status FROM message_outbox WHERE id=$1")
            .bind(old_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        finish(db, pool).await;

        let output = "재시작으로 이 턴 출력 일부가 전달되지 않았을 수 있음.";
        assert_eq!(posts.len(), 1);
        assert!(posts[0].1["content"].as_str().unwrap().contains(output));
        assert_eq!(old_state, "cancelled");
        let [old, sent] = entries.try_into().unwrap();
        assert_eq!(old.4, sent.4);
        assert_eq!(sent.6, "sent");
        assert!(sent.5.lines().next().unwrap().contains(output));
        assert_eq!(snapshot(&custody), before);
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn pending_input_notice_is_replaced_by_real_output_notice_pg() {
        assert_input_notice_replaced_by_output(true).await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn claimed_input_notice_is_replaced_by_real_output_notice_pg() {
        assert_input_notice_replaced_by_output(false).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn delivered_input_does_not_withdraw_another_nodes_output_notice_pg() {
        use crate::domain::bot_role::UtilityBotRole;
        use crate::server::outbox_worker::{drain_message_outbox_once, origin_fixture::Discord};
        use crate::services::discord::session_notice_delivery::register_test_provider;
        use crate::services::tui_input::human_frame::history::v2::native::Disposition;
        use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;

        let (env, db, pool) = harness("remote output notice with delivered input")
            .await
            .expect("mandatory PostgreSQL fixture");
        let channel = 72_280_700;
        let mock = Discord::new().await;
        let registry = mock.registry().await;
        let http = registry
            .utility_bot_http_clone(UtilityBotRole::Notify)
            .await
            .unwrap();
        let _provider =
            register_test_provider(&registry, CLAUDE.as_str(), channel, http, pool.clone()).await;
        let turn = tui_direct(&env, channel, true);
        preserve_before_boot_reap(&env.dir(), &CLAUDE);
        let [output] = notices(&custody(&env), &CLAUDE).try_into().unwrap();
        let output_warning = "출력 일부가 전달되지 않았을 수 있음";
        assert!(output.text.contains(output_warning));
        assert_eq!(
            enqueue_custody_notices(&custody(&env), &CLAUDE, Some(&pool)).await,
            1
        );

        let follower = tempfile::tempdir().unwrap();
        let shared = Arc::new(pool.clone());
        env.with_root(follower.path(), async {
            let runtime = follower.path().join("runtime");
            native_attempt(&runtime, channel, "refused", NativeOutcome::NotSent);
            let [input] = notices(&runtime.join("discord_custody/claude"), &CLAUDE)
                .try_into()
                .unwrap();
            assert_eq!(input.session, output.session);
            assert!(input.text.contains("이 턴의 입력이 전달되지 않았습니다"));
            let path = runtime.join("injected_frames.json");
            let target = serde_json::json!({
                "host": "herdr", "owner": "fixture-pane", "execution_nonce": path
            });
            let receipt = Fixture::at_message(path, channel, turn.user_msg_id, false, target);
            assert!(
                receipt
                    .history
                    .record_native_outcome(
                        "native-fixture",
                        &receipt.ticket,
                        &Fixture::outcome(Disposition::Executed),
                    )
                    .unwrap()
            );
            assert_eq!(
                drain_message_outbox_once(&shared, &registry, "remote-send-output").await,
                1
            );
        })
        .await;
        let entries = rows(&pool).await;
        let posts = mock.posts();
        finish(db, pool).await;

        let [entry] = entries.try_into().unwrap();
        assert_eq!(entry.6, "sent");
        assert_eq!(entry.5, output.text);
        assert_eq!(posts.len(), 1);
        assert!(
            posts[0].1["content"]
                .as_str()
                .unwrap()
                .contains(output_warning)
        );
    }

    // Contract: once a follower delivers a message, its kept refused copy raises no input notice and a
    // queued one is cancelled before send; undelivered input and lost output keep their notices.
    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn delivered_message_withdraws_its_input_notice_before_send_pg() {
        use crate::domain::bot_role::UtilityBotRole;
        use crate::server::outbox_worker::{drain_message_outbox_once, origin_fixture::Discord};
        use crate::services::discord::inflight::removal::custody_notice::enqueue_custody_notices;
        use crate::services::discord::inflight::removal::custody_notice_test_support::{
            NativeOutcome, custody, finish, harness, native_attempt, rows, tui_direct,
        };
        use crate::services::discord::session_notice_delivery::register_test_provider;
        use crate::services::tui_input::human_frame::history::v2::native::Disposition;
        use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;
        use std::sync::Arc;

        let (env, db, pool) = harness("input notice against delivery evidence")
            .await
            .expect("mandatory PostgreSQL fixture");
        let (delivered, undelivered, lost) = (72_285_100, 72_285_200, 72_285_300);
        let mock = Discord::for_channels(&[delivered, undelivered, lost]).await;
        let registry = mock.registry().await;
        let http = registry
            .utility_bot_http_clone(UtilityBotRole::Notify)
            .await
            .unwrap();
        let runtime = env.dir().with_file_name("");
        let mut providers = Vec::new();
        for channel in [delivered, undelivered, lost] {
            let (http, pool) = (http.clone(), pool.clone());
            let provider = register_test_provider(&registry, CLAUDE.as_str(), channel, http, pool);
            providers.push(provider.await);
            let refused = format!("refused-{channel}");
            native_attempt(&runtime, channel, &refused, NativeOutcome::NotSent);
        }
        tui_direct(&env, lost, true);
        crate::services::discord::inflight::removal::boot_custody::preserve_before_boot_reap(
            &env.dir(),
            &CLAUDE,
        );
        let custody = custody(&env);
        let first = enqueue_custody_notices(&custody, &CLAUDE, Some(&pool)).await;
        assert_eq!(first, 3);

        // A follower then executes each message; its settled record lands in the passive list.
        let mut passive = Vec::new();
        for channel in [delivered, lost] {
            let path = runtime.join(format!("follower-{channel}.json"));
            let target =
                serde_json::json!({"host":"herdr","owner":"fixture-pane","execution_nonce":path});
            let f = Fixture::at_message(path.clone(), channel, channel + 1, false, target);
            let outcome = Fixture::outcome(Disposition::Executed);
            let (h, ns) = (&f.history, "native-fixture");
            assert!(h.record_native_outcome(ns, &f.ticket, &outcome).unwrap());
            assert!(h.ack_native_cleanup(ns, &f.ticket, &outcome).unwrap());
            let identity = &f.ticket.key["identity"];
            h.project(&serde_json::json!({"namespace":ns,"head_injection":null,
                "retained_inputs":[],"terminal_identities":[{"identity":identity}]}))
                .unwrap();
            let value: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            passive.extend(value["passive"].as_array().unwrap().clone());
        }
        let frames = serde_json::json!({"version":3,"live":[],"planned":[],"passive":passive});
        fs::write(runtime.join("injected_frames.json"), frames.to_string()).unwrap();

        let shared = Arc::new(pool.clone());
        for _ in 0..3 {
            drain_message_outbox_once(&shared, &registry, "send-custody-notices").await;
        }
        let again = enqueue_custody_notices(&custody, &CLAUDE, Some(&pool)).await;
        let posts = mock.posts();
        let entries = rows(&pool).await;
        finish(db, pool).await;

        assert_eq!(again, 0, "a withdrawn input notice is not queued again");
        let mut states: Vec<_> = entries
            .iter()
            .map(|row| (row.0.clone(), row.6.clone()))
            .collect();
        states.sort();
        let state = |channel: u64, status: &str| (format!("channel:{channel}"), status.to_owned());
        let expected = [
            (delivered, "cancelled"),
            (undelivered, "sent"),
            (lost, "sent"),
        ];
        assert_eq!(
            states,
            expected.map(|(channel, status)| state(channel, status))
        );
        let posted: String = posts
            .iter()
            .map(|post| post.1["content"].to_string())
            .collect();
        assert_eq!(posts.len(), 2, "{posted}");
        assert!(
            posted.contains("이 턴의 입력이 전달되지 않았습니다"),
            "{posted}"
        );
        assert!(
            posted.contains("출력 일부가 전달되지 않았을 수 있음"),
            "{posted}"
        );
    }
}

#[cfg(test)]
#[cfg(unix)]
mod herdr_server_replaced_dequeue_tests {
    use std::os::unix::net::UnixListener;

    use poise::serenity_prelude::ChannelId;

    use crate::services::discord::make_shared_data_for_tests_with_storage;
    use crate::services::discord::recovery_engine::herdr_row_end::owner;
    use crate::services::discord::recovery_engine::herdr_server_replaced::test_support::{
        CHANNEL, Fx,
    };
    use crate::services::provider::ProviderKind;
    use crate::services::session_host::ServerWitness;

    /// The automatic dequeue keeps the input queued behind a replaced server and dequeues as before
    /// behind the granted one.
    #[tokio::test(flavor = "current_thread")]
    async fn the_dequeue_holds_only_behind_a_replaced_server_pg() {
        let fx = Fx::new(make_shared_data_for_tests_with_storage).await;
        fx.bound().await;
        let _listener = UnixListener::bind(fx.socket()).unwrap();
        let current = fx.current();
        let channel = ChannelId::new(CHANNEL);
        fx.grant(current.clone());
        assert!(!owner::hold_queue(&fx.shared, &ProviderKind::Claude, channel).await);
        fx.grant(ServerWitness {
            pid: current.pid + 1,
            ..current
        });
        assert!(owner::hold_queue(&fx.shared, &ProviderKind::Claude, channel).await);
        fx.close().await;
    }
}
