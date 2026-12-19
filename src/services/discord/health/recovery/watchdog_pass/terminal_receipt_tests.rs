//! A failed carried-turn receipt survives the automatic empty-orphan cleaner.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::o_stall_tests::watcher;
use super::*;
use crate::db::turns::TerminalOutcome;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::inflight::{self, InflightTurnState};
use crate::services::tui_o::writer::actor::{Owing, Undelivered};
use crate::services::tui_o::writer::host::OwedView;

const PROVIDER: ProviderKind = ProviderKind::Claude;

struct Fixture {
    shared: Arc<SharedData>,
    pool: sqlx::PgPool,
    registry: HealthRegistry,
    channel: ChannelId,
    row_path: PathBuf,
    user_msg_id: u64,
    o_task: tokio::task::JoinHandle<()>,
    captured: Arc<AtomicU64>,
    _keep: Vec<Box<dyn std::any::Any>>,
}

impl Fixture {
    async fn new(channel: u64, turn_mode: bool, origins: bool, answer: Option<&str>) -> Self {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let source_root = tempfile::tempdir().unwrap();
        let binding = discord::health::BindingRoot::enter(source_root.path());
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let mut shared = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = 6;
        let path = source_root.path().join(format!("{channel}.jsonl"));
        let mut transcript =
            "{\"type\":\"user\",\"uuid\":\"receipt-input\",\"message\":{\"content\":\"input\"}}\n"
                .to_owned();
        if let Some(answer) = answer {
            let record = serde_json::json!({"type":"assistant","uuid":"receipt-answer",
                "apiBlockIndex":0,"message":{"id":"answer","content":[{"type":"text","text":answer}]}});
            transcript.push_str(&record.to_string());
            transcript.push('\n');
        }
        transcript.push_str("{\"type\":\"system\",\"subtype\":\"turn_duration\"}\n");
        std::fs::write(&path, transcript).unwrap();
        let session = format!("AgentDesk-claude-7807-receipt-{channel}");
        let ready = discord::health::ReadyPane::mark(&session);
        let live = crate::services::tmux_diagnostics::PaneLivenessOverrideGuard::set(
            &session,
            crate::services::platform::tmux::PaneLiveness::Live,
        );
        let confirmation = discord::health::bind_turn_mode_transcript(
            &shared, &PROVIDER, channel, &session, &path,
        );
        let confirmation = turn_mode.then_some(confirmation);
        let handle = watcher(&session, &path);
        handle
            .last_heartbeat_ts_ms
            .store(chrono::Utc::now().timestamp_millis(), Ordering::Relaxed);
        shared.tmux_watchers.insert(ChannelId::new(channel), handle);
        let owned = crate::services::tui_o::cutover::test_override::force_channels(&[(
            channel,
            RuntimeHandoffKind::ClaudeTui,
        )]);

        let user_msg_id = channel + 100;
        let mut row = InflightTurnState::new(
            PROVIDER,
            channel,
            None,
            7,
            user_msg_id,
            user_msg_id + 1,
            "input".into(),
            Some(format!("receipt-session-{channel}")),
            Some(session),
            Some(path.display().to_string()),
            None,
            0,
        );
        row.born_generation = 5;
        row.turn_nonce = Some(format!("receipt-nonce-{channel}"));
        if origins {
            row.input_origin_ids = vec![format!("receipt-origin-{channel}")];
        }
        inflight::save_inflight_state(&row).unwrap();
        let row_path = inflight::inflight_state_path(
            &inflight::inflight_runtime_root().unwrap(),
            &PROVIDER,
            channel,
        );
        discord::health::settled_reason(&shared, &PROVIDER, channel).await;

        let owing = Owing::default();
        let captured = Arc::new(AtomicU64::new(std::fs::metadata(&path).unwrap().len()));
        let o_captured = captured.clone();
        crate::services::tui_o::writer::host::process_readiness().track_owed_for_test(
            channel,
            OwedView {
                published: owing.published.subscribe(),
                demand: owing.demand.clone(),
            },
        );
        let o_task = tokio::spawn(crate::test_support::wait::await_within(
            async move {
                loop {
                    if owing.demand.wanted() {
                        let through = o_captured.load(Ordering::Relaxed);
                        owing.published.send_replace(Some(Undelivered {
                            asked: owing.demand.asked(),
                            captured: if through == u64::MAX {
                                Vec::new()
                            } else {
                                vec![(
                                    path.clone(),
                                    std::fs::metadata(&path).ok().map_or((0, 0), |meta| {
                                        crate::services::tui_o::shadow::capture::file_identity(
                                            &meta,
                                        )
                                    }),
                                    through,
                                )]
                            },
                            ..Undelivered::default()
                        }));
                    }
                    tokio::task::yield_now().await;
                }
            },
            Duration::from_secs(30),
        ));
        let registry = HealthRegistry::new();
        registry
            .register(PROVIDER.as_str().to_string(), shared.clone())
            .await;
        Self {
            shared,
            pool,
            registry,
            channel: ChannelId::new(channel),
            row_path,
            user_msg_id,
            o_task,
            captured,
            _keep: vec![
                Box::new(db),
                Box::new(owned),
                Box::new(confirmation),
                Box::new(live),
                Box::new(ready),
                Box::new(binding),
                Box::new(source_root),
                Box::new(runtime),
            ],
        }
    }

    fn row(&self) -> Option<InflightTurnState> {
        inflight::load_inflight_state_read_only(&PROVIDER, self.channel.get())
    }

    fn age_row(&self) -> InflightTurnState {
        let mut row = self.row().expect("the failed receipt keeps its row");
        row.updated_at = (chrono::Local::now()
            - chrono::Duration::seconds(STALL_WATCHDOG_THRESHOLD_SECS as i64 + 60))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
        std::fs::write(&self.row_path, serde_json::to_vec(&row).unwrap()).unwrap();
        let aged = inflight::parse_updated_at_unix(&row.updated_at).unwrap();
        filetime::set_file_mtime(&self.row_path, filetime::FileTime::from_unix_time(aged, 0))
            .unwrap();
        row
    }

    async fn assert_empty_orphan_candidate(&self) {
        let snapshot = self
            .registry
            .snapshot_watcher_state_for_shared(&PROVIDER, self.shared.clone(), self.channel.get())
            .await
            .expect("the live watcher exposes this channel");
        assert!(inflight_completed_stale_leak_detected(
            snapshot.attached,
            snapshot.desynced,
            snapshot.inflight_state_present,
            snapshot.mailbox_active_user_msg_id,
            snapshot.inflight_updated_at.as_deref(),
            snapshot.tmux_session_alive,
            chrono::Utc::now().timestamp(),
            STALL_WATCHDOG_THRESHOLD_SECS,
        ));
        let row = self.row().unwrap();
        assert!(
            row.restart_mode.is_none(),
            "a restart guard cannot mask the cleaner"
        );
        assert!(row.managed_submission.is_none());
        assert!(row.full_response.is_empty());
        assert_eq!(row.response_sent_offset, 0);
        assert!(!row.terminal_delivery_committed);
        assert!(completed_stale_no_answer_orphan_should_clean(
            row.terminal_delivery_committed,
            row.user_msg_id,
        ));
        let mailbox = discord::mailbox_snapshot(&self.shared, self.channel).await;
        assert!(mailbox.cancel_token.is_none());
        assert!(mailbox.active_user_message_id.is_none());
    }

    async fn pass(&self) {
        run_stall_watchdog_pass(&self.registry, &PROVIDER).await;
    }

    fn archive_count(&self) -> usize {
        let prefix = format!("{}.json.turn-mode-carried-turn", self.channel.get());
        std::fs::read_dir(inflight::inflight_runtime_root().unwrap().join("archive"))
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
                    .count()
            })
            .unwrap_or(0)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.o_task.abort();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn failed_carried_receipt_survives_stale_orphan_health_and_settles_once_pg() {
    let _absence = watcher_respawn::lock_watcher_absence_for_test().await;
    for (channel, origins) in [(7_807_701, false), (7_807_702, true)] {
        let fx = Fixture::new(channel, true, origins, None).await;
        let options = fx.pool.connect_options().as_ref().clone();
        assert!(fx.row().unwrap().terminal_receipt.is_none());
        fx.pool.close().await;
        fx.pass().await;
        let marked = fx.row().expect("a failed PG commit keeps the carried row");
        let stamp = marked
            .terminal_receipt
            .expect("the health pass stamped its failed commit");
        assert_eq!(stamp.outcome, TerminalOutcome::Completed);
        assert_eq!(fx.archive_count(), 0);

        let aged = fx.age_row();
        fx.assert_empty_orphan_candidate().await;
        fx.pass().await;
        let kept = fx
            .row()
            .expect("the empty-orphan cleaner must preserve a pending receipt");
        assert_eq!(kept.terminal_receipt, Some(stamp));
        assert_eq!(
            kept.updated_at, aged.updated_at,
            "retrying a stamp must not refresh its age"
        );
        assert_eq!(kept.save_generation, aged.save_generation);
        assert_eq!(fx.archive_count(), 0);

        let recovered_pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect_with(options)
            .await
            .unwrap();
        let recovered =
            discord::make_shared_data_for_tests_with_storage(Some(recovered_pool.clone()));
        assert!(discord::receipt_settle::settle_marked_row(&recovered, &PROVIDER, channel).await);
        assert!(fx.row().is_none());
        let turn_id = format!("discord:{channel}:{}", fx.user_msg_id);
        let terminal: (String, chrono::DateTime<chrono::Utc>, Vec<String>) = sqlx::query_as(
            "SELECT terminal_outcome, terminal_confirmed_at, consumed_origin_ids FROM turns WHERE turn_id=$1",
        )
        .bind(&turn_id)
        .fetch_one(&recovered_pool)
        .await
        .unwrap();
        assert_eq!(terminal.0, "completed");
        assert_eq!(
            terminal.1.timestamp_micros(),
            stamp.confirmed_at.timestamp_micros()
        );
        assert_eq!(terminal.2, aged.input_origin_ids);
        assert!(!discord::receipt_settle::settle_marked_row(&recovered, &PROVIDER, channel).await);
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM turns WHERE turn_id=$1")
            .bind(&turn_id)
            .fetch_one(&recovered_pool)
            .await
            .unwrap();
        assert_eq!(count, 1, "the retained receipt settles exactly once");
        recovered_pool.close().await;
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn unmarked_empty_orphan_still_clears_on_the_stale_health_pass_pg() {
    let _absence = watcher_respawn::lock_watcher_absence_for_test().await;
    for (channel, o_owned) in [(7_807_703, false), (7_807_706, true)] {
        let fx = Fixture::new(channel, false, false, None).await;
        let _legacy =
            (!o_owned).then(|| crate::services::tui_o::cutover::test_override::force_channels(&[]));
        let _ = completed_row(&fx, "");
        fx.captured.store(u64::MAX, Ordering::Relaxed);
        let aged = fx.age_row();
        assert!(aged.terminal_receipt.is_none());
        fx.assert_empty_orphan_candidate().await;
        fx.pass().await;
        assert!(
            fx.row().is_none(),
            "the empty orphan still clears (O={o_owned})"
        );
        assert_eq!(fx.archive_count(), 0);
    }
}

#[cfg(unix)]
fn completed_row(fx: &Fixture, answer: &str) -> (InflightTurnState, i64) {
    let mut row = fx.row().unwrap();
    let generation = crate::services::tmux_common::spawn_markers::stamp_session_generation_marker(
        row.tmux_session_name.as_deref().unwrap(),
    )
    .expect("a generation for the watched transcript");
    let metadata = std::fs::metadata(row.output_path.as_deref().unwrap()).unwrap();
    row.session_id = Some("parent".into());
    row.last_offset = metadata.len();
    row.tui_terminal_generation_mtime_ns = Some(generation);
    row.tui_terminal_source_file_identity = Some(
        crate::services::tui_o::shadow::capture::file_identity(&metadata),
    );
    row.full_response = answer.into();
    row.response_sent_offset = row.full_response.len();
    inflight::save_inflight_state(&row).unwrap();
    (row, generation)
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn completed_idle_row_releases_front_after_terminal_delivery_pg() {
    let _absence = watcher_respawn::lock_watcher_absence_for_test().await;
    completed_idle_row_releases_front(7_807_704, true, None).await;
    completed_idle_row_releases_front(7_807_705, false, None).await;
    completed_idle_row_releases_front(7_807_706, true, Some("herdr")).await;
    completed_idle_row_releases_front(7_807_707, true, Some("tmux")).await;
    completed_idle_row_releases_front(7_807_708, true, Some("tmux-drain")).await;

    let fx = Fixture::new(7_807_709, false, true, Some("delivered")).await;
    let (mut malformed, _) = completed_row(&fx, "delivered");
    malformed.tmux_execution_nonce = Some(String::new());
    inflight::save_inflight_state(&malformed).unwrap();
    fx.pass().await;
    assert_eq!(fx.row().unwrap().user_msg_id, malformed.user_msg_id);
}

#[cfg(unix)]
async fn completed_idle_row_releases_front(channel: u64, o_owned: bool, host: Option<&str>) {
    use discord::busy_followup_retry_store as retry;
    use discord::runtime_store::set_process_generation_for_tests;
    struct ResetGeneration;
    impl Drop for ResetGeneration {
        fn drop(&mut self) {
            set_process_generation_for_tests(None);
        }
    }
    use crate::services::discord::outbound::delivery_record::{
        DeliveredCommit, write_delivered_frontier,
    };
    use crate::services::discord::queue_io::cancel_backstop_test_support::set_owner_wake_for_tests;
    use crate::services::discord::queue_io::input_owner::{
        admission::{self, Admission, AdmissionTicket},
        drive::{self, Drive},
        effect::{Completion, PreparedPayload},
        pump,
    };
    use crate::services::turn_orchestrator::PendingQueueItem;
    use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};
    use serde_json::json;

    let answer = "the earlier answer";
    let fx = Fixture::new(channel, false, true, Some(answer)).await;
    let _legacy =
        (!o_owned).then(|| crate::services::tui_o::cutover::test_override::force_channels(&[]));
    let (mut completed, generation) = completed_row(&fx, answer);
    let _reset = (host == Some("tmux-drain")).then(|| {
        set_process_generation_for_tests(Some(6));
        completed.restart_mode = Some(crate::domain::lifecycle::InflightRestartMode::DrainRestart);
        completed.restart_generation = Some(5);
        ResetGeneration
    });
    if let Some(host) = host {
        if host == "herdr" {
            completed.hosted_execution_nonce = Some("native-watchdog".into());
        } else {
            completed.tmux_execution_nonce = Some(uuid::Uuid::new_v4().simple().to_string());
        }
        retry::bind_notice_if_absent(
            &PROVIDER,
            channel,
            completed.user_msg_id,
            completed.current_msg_id,
        )
        .unwrap();
        inflight::save_inflight_state(&completed).unwrap();
    }
    let session = completed.tmux_session_name.clone().unwrap();
    let path = completed.output_path.clone().unwrap();
    let end = completed.last_offset;
    let deliver_through = |offset| {
        if o_owned {
            fx.captured.store(offset, Ordering::Relaxed);
        } else {
            write_delivered_frontier(
                &PROVIDER,
                channel,
                &session,
                DeliveredCommit {
                    range: (0, offset),
                    generation_mtime_ns: generation,
                    attempts: 0,
                    panel_msg_id: Some(completed.current_msg_id),
                    panel_channel_id: Some(channel),
                },
            )
            .unwrap();
        }
    };
    assert_eq!(
        discord::health::settled_reason(&fx.shared, &PROVIDER, fx.channel.get()).await,
        "closed"
    );
    let age = chrono::Utc::now().timestamp()
        - inflight::parse_updated_at_unix(&completed.updated_at).unwrap();
    assert!((0..600).contains(&age));

    let channel = fx.channel;
    let mailbox = fx.shared.mailbox(channel);
    let persistence = discord::queue_dispatch::persistence_context(&fx.shared, &PROVIDER, channel);
    mailbox
        .v2_ensure_channel(&persistence, channel)
        .await
        .unwrap();
    let next = 1_693_962_933_334_000_000_u64;
    let item: PendingQueueItem = serde_json::from_value(json!({
        "author_id":7, "message_id":next, "channel_id":channel.get(),
        "source_message_ids":[next], "queued_generation":6, "text":"next input"
    }))
    .unwrap();
    let ticket = AdmissionTicket::new();
    assert!(matches!(
        admission::admit(&mailbox, &item, ticket).await,
        Admission::Accepted(_)
    ));
    let (blocked, mut refusals) = tokio::sync::mpsc::unbounded_channel();
    let (started, mut starts) = tokio::sync::mpsc::unbounded_channel();
    let handoff_mailbox = mailbox.clone();
    let successor_session = session.clone();
    let successor_path = path.clone();
    let drive = Arc::new(Drive {
        mailbox: mailbox.clone(),
        channel: channel.get(),
        notice: None,
        settled: None,
        handoff: Arc::new(move |front| {
            let (mailbox, blocked, started) =
                (handoff_mailbox.clone(), blocked.clone(), started.clone());
            let (session, path) = (successor_session.clone(), successor_path.clone());
            Box::pin(async move {
                let mut successor = InflightTurnState::new(
                    PROVIDER,
                    channel.get(),
                    None,
                    7,
                    front.1.message_id,
                    0,
                    front.1.text.clone(),
                    Some("parent".into()),
                    Some(session),
                    Some(path),
                    None,
                    end,
                );
                successor.turn_nonce = Some("next-turn-nonce".into());
                match inflight::save_inflight_state_create_new(&successor) {
                    Err(inflight::CreateNewInflightError::AlreadyExists) => {
                        let hold = mailbox
                            .v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front));
                        hold.await?;
                        blocked.send(()).unwrap();
                        return Err("foreign inflight row".into());
                    }
                    other => other.unwrap(),
                }
                let claim = drive::claim_turn(&mailbox, next, &front)
                    .await?
                    .expect("woken queue head");
                let prepared = PreparedPayload {
                    frame: front.1.text.clone(),
                    sources: vec![],
                    attempt: json!({"nonce":"completed-idle-next","provider":"claude",
                        "target":{"host":"tmux","owner":"completed-idle-fixture","root":"/fixture",
                            "execution_nonce":"completed-idle-next"},
                        "source":{"kind":"pre_source","expected_session_id":null,
                            "expected_transcript":null,"binding_watermark":null}}),
                };
                let completion = pump::submit_front(
                    &mailbox,
                    Some(claim),
                    prepared,
                    Arc::new(|| 10_000),
                    Box::new(|_| Ok(Completion::Submitted)),
                )
                .await?;
                assert_eq!(completion, Completion::Submitted);
                started.send(front.1.message_id).unwrap();
                Ok(())
            })
        }),
    });
    let wake_drive = drive.clone();
    assert!(
        set_owner_wake_for_tests(
            channel,
            Some(Arc::new(move || drive::wake(wake_drive.clone())))
        )
        .is_none()
    );
    struct WakeHook(ChannelId);
    impl Drop for WakeHook {
        fn drop(&mut self) {
            set_owner_wake_for_tests(self.0, None);
        }
    }
    let _hook = WakeHook(channel);

    deliver_through(end - 1);
    drive::wake(drive);
    await_within(refusals.recv(), WAIT_CAP)
        .await
        .expect("the durable row blocks the front");
    await_within(fx.pass(), WAIT_CAP).await;
    assert_eq!(fx.row().unwrap().user_msg_id, completed.user_msg_id);
    if host.is_some() {
        assert_eq!(
            retry::load(&PROVIDER, channel.get(), completed.user_msg_id)
                .unwrap()
                .notice_message_id,
            completed.current_msg_id
        );
    }
    let waiting = mailbox
        .v2_request(|slot| slot.as_ref().unwrap().json())
        .await
        .unwrap();
    assert_eq!(waiting["items"][0]["message_id"], next);
    assert!(starts.try_recv().is_err());

    deliver_through(end);
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    await_within(fx.pass(), WAIT_CAP).await;
    let resumed = poll_within(
        async || starts.try_recv().map_err(|error| error.to_string()),
        deadline.saturating_duration_since(std::time::Instant::now()),
        "the watchdog must start the same queue head within 60 seconds",
    )
    .await;
    assert_eq!(resumed, Ok(next));
    let successor = fx.row().expect("the successor owns the inflight row");
    assert_eq!(successor.user_msg_id, next);
    assert_eq!(
        discord::status_panel_orphan_store::is_queued(
            &PROVIDER,
            &fx.shared.token_hash,
            channel.get(),
            completed.current_msg_id,
        ),
        host.is_some()
    );
    assert!(retry::load(&PROVIDER, channel.get(), completed.user_msg_id).is_none());
    let queue = mailbox
        .v2_request(|slot| slot.as_ref().unwrap().json())
        .await
        .unwrap();
    assert_eq!(queue["items"].as_array().unwrap().len(), 0);

    use discord::tmux::tmux_watcher::terminal_relay_plan::{
        TerminalRelayPlanContext, TerminalRelayPlanLocals, TerminalRelayPlanOutcome,
        TerminalRelayPlanState, run_terminal_relay_plan,
    };
    use discord::tmux::tmux_watcher::turn_identity::watcher_soft_terminal_has_turn_authority;
    let meta = std::fs::metadata(&path).unwrap();
    let file = crate::services::tui_o::shadow::capture::file_identity(&meta);
    let reset = fx.shared.relay_frontier_token(channel).reset_incarnation;
    let http = Arc::new(serenity::Http::new("fixture-no-network"));
    let before = Some(successor);
    let context = TerminalRelayPlanContext {
        evidence_source: Some(file),
        source_epoch: Some((generation, reset)),
        http: &http,
        shared: &fx.shared,
        channel_id: channel,
        watcher_provider: &PROVIDER,
        tmux_session_name: &session,
        output_path: &path,
        inflight_before_relay: &before,
        cached_relay_producer: &None,
        prompt_anchor_present_before_relay: false,
        external_input_lease_before_relay: false,
        session_bound_relay_turn_fully_mirrored: false,
        session_bound_relay_turn_first_forwarded_sequence: None,
        split_trailing_turn_follows: false,
        startup_soft_terminal_authority: watcher_soft_terminal_has_turn_authority(
            Some(&completed),
            &session,
            0,
            completed.turn_nonce.as_deref(),
        ),
    };
    let tail = String::new();
    for _ in 0..2 {
        let locals = TerminalRelayPlanLocals {
            current_offset: end,
            data_start_offset: 0,
            turn_data_start_offset: 0,
            all_data: &tail,
            full_response: &completed.full_response,
            restored_response_seed: &Default::default(),
            response_sent_offset: 0,
            has_assistant_response: true,
            terminal_kind: Some(discord::tmux::WatcherTerminalKind::HardResult),
            task_notification_kind: None,
            assistant_text_seen: true,
            fresh_assistant_text_seen: true,
            tool_state: &discord::tmux::WatcherToolState::new(),
            placeholder_msg_id: None,
            status_panel_msg_id: None,
        };
        let mut state = TerminalRelayPlanState {
            all_data_session_bound_relay_ack: &mut None,
            monitor_auto_turn_claimed: &mut false,
            monitor_auto_turn_finished: &mut false,
            monitor_auto_turn_synthetic_msg_id: &mut None,
            monitor_auto_turn_ledger_generation: &mut None,
        };
        assert!(
            matches!(
                await_within(
                    run_terminal_relay_plan(&context, locals, &mut state),
                    WAIT_CAP
                )
                .await,
                TerminalRelayPlanOutcome::ContinueWatcherLoop
            ),
            "the covered frame must bypass all sending and finalization"
        );
    }
    await_within(fx.pass(), WAIT_CAP).await;
    assert!(starts.try_recv().is_err());
    let kept = fx.row().unwrap();
    assert_eq!(kept.user_msg_id, next);
    assert_eq!(
        kept.save_generation,
        before.as_ref().unwrap().save_generation
    );
    assert!(kept.full_response.is_empty());
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM turns WHERE turn_id=$1 AND terminal_outcome='completed'",
    )
    .bind(format!("discord:{channel}:{}", completed.user_msg_id))
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(count, 1);
}
