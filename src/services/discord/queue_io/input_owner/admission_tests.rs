// Windows has no directory fsync, so the queued V2 owner these tests adopt refuses every commit.
#![cfg(unix)]

use super::queue_io::input_owner::drive::{self, Drive, Front, Handoff};
use super::queue_io::input_owner::effect::{Completion, Leaf, PreparedPayload};
use super::queue_io::input_owner::{held_watch, pump};
use crate::config::TestRuntimeRootGuard;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::inflight::{self, InflightTurnState, RelayOwnerKind};
use crate::services::discord::router::message_handler::{OwnerTurn, owner_drive_for_test};
use crate::services::discord::turn_completion_events::{self, TurnCompletionPhase};
use crate::services::discord::turn_finalizer::{
    FinalizeContext, FinalizeOutcome, TerminalEvent, TurnKey,
};
use crate::services::discord::{SharedData, make_shared_data_for_tests_with_storage};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_orchestrator::{ChannelMailboxHandle, PendingQueueItem};
use serde_json::{Value, json};
use serenity::model::id::{ChannelId, MessageId, UserId};
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

mod claude_transcript_tests {
    use super::{
        BOUND, CLAUDE_IDLE, Capture, ClaudeSource, LOOK, OLD_MESSAGE, RETRY, Rig, SAMPLES,
        WitnessSample, step,
    };
    use crate::config::TestRuntimeRootGuard;
    use crate::services::claude_tui::readiness::{self, tests::Rig as TranscriptRig};
    use crate::services::discord::turn_completion_events;
    use crate::services::provider::ProviderKind;
    use crate::services::tui_turn_state::{self, ToolCalls, TuiTurnState};
    use serde_json::json;

    fn completed_transcript(rig: &TranscriptRig, subsequent: &str) {
        let mut text = String::new();
        for mut record in [
            json!({"type":"user","message":{"content":"hi"}}),
            json!({"type":"assistant","message":{"content":[{"type":"text","text":"done"}]}}),
            json!({"type":"result","result":"done"}),
            json!({"type":"mode","mode":"default"}),
            json!({"type":"permission-mode","mode":"default"}),
            json!({"type":"pr-link","url":"https://example.com/pr/1"}),
        ] {
            record["sessionId"] = json!(rig.ctx.expected_native_session_id);
            text.push_str(&record.to_string());
            text.push('\n');
        }
        text.push_str(subsequent);
        std::fs::write(&rig.path, text).unwrap();
    }

    fn capture(channel: u64, transcript: &TranscriptRig) -> Capture {
        claude_capture(channel, transcript, WitnessSample::at("herdr", CLAUDE_IDLE))
    }

    fn claude_capture(channel: u64, transcript: &TranscriptRig, sample: WitnessSample) -> Capture {
        let capture = Capture::new(channel, sample);
        SAMPLES
            .lock()
            .unwrap()
            .get_mut(&channel)
            .unwrap()
            .claude_source = Some(ClaudeSource {
            session: transcript.session.clone(),
            path: transcript.path.clone(),
        });
        capture
    }

    #[tokio::test(start_paused = true)]
    async fn background_task_lease_releases_only_after_foreground_ends() {
        use std::fs::OpenOptions;
        use std::io::Write;

        const WAITING: &str = concat!(
            "Done\n✻ Waiting for 1 background agent to finish\n",
            "────────────────────────────────────────────────────\n❯ \n",
            "────────────────────────────────────────────────────\n",
            "  🤖 Opus(H) │ 7% │ MCP: 2\n",
            "  ⏵⏵ bypass permissions on (shift+tab to cycle)"
        );
        let _root = TestRuntimeRootGuard::with_isolated_config();
        for (channel, host) in [(84_352, "herdr"), (84_353, "tmux")] {
            let transcript = TranscriptRig::new();
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&transcript.path)
                .unwrap();
            let mut append = |rows: &[serde_json::Value]| {
                for row in rows {
                    let mut row = row.clone();
                    row["sessionId"] = json!(transcript.ctx.expected_native_session_id);
                    writeln!(file, "{row}").unwrap();
                }
            };
            append(&[
                json!({"type":"user","message":{"content":"Start an agent and summarize"}}),
                json!({"type":"assistant","message":{"content":[
                    {"type":"tool_use","id":"task","name":"Task","input":{"run_in_background":true}}
                ]}}),
                json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"task","content":"launched"}]},
                    "toolUseResult":{"status":"async_launched","isAsync":true,"agentId":"child"}}),
                json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"read","name":"Read"}]}}),
            ]);
            let rig = Rig::open(channel, ProviderKind::Claude, None, true).await;
            let capture =
                claude_capture(channel, &transcript, WitnessSample::at(host, CLAUDE_IDLE));
            rig.lease(Some(OLD_MESSAGE)).await;
            let mut events = turn_completion_events::subscribe_turn_completion_events(&rig.shared);
            rig.hold().await;

            step(BOUND).await;
            rig.kept().await;
            assert_eq!(
                tui_turn_state::provider_tool_calls(&ProviderKind::Claude, &transcript.path),
                ToolCalls::Open
            );
            append(&[
                json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"read","content":"data"}]}}),
                json!({"type":"assistant","message":{"stop_reason":"end_turn","content":[{"type":"text","text":"Done"}]}}),
                json!({"type":"system","subtype":"turn_duration","durationMs":1}),
                json!({"type":"mode","mode":"default"}),
                json!({"type":"permission-mode","mode":"default"}),
                json!({"type":"assistant","isSidechain":true,"agentId":"child","message":{"content":[
                    {"type":"tool_use","id":"child-tool","name":"Read"}
                ]}}),
            ]);
            capture.next([WitnessSample::at(host, WAITING)]);
            step(RETRY).await;
            step(LOOK).await;
            step(LOOK).await;
            rig.accept(&mut events).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn hold_bound_target_incident_claude_post_completion_metadata_releases_once() {
        let _root = TestRuntimeRootGuard::with_isolated_config();
        let transcript = TranscriptRig::new();
        completed_transcript(&transcript, "");
        assert_eq!(
            tui_turn_state::observe_claude_jsonl_running_turn_state(&transcript.path),
            TuiTurnState::Unknown
        );
        assert_eq!(
            tui_turn_state::provider_tool_calls(&ProviderKind::Claude, &transcript.path),
            ToolCalls::Closed
        );
        assert!(tui_turn_state::jsonl_completion_scan_idle(
            &ProviderKind::Claude,
            &transcript.path
        ));
        assert!(
            transcript.ready(),
            "the binding has a current readiness proof"
        );

        let rig = Rig::open(84_343, ProviderKind::Claude, None, true).await;
        let capture = capture(rig.channel.get(), &transcript);
        rig.lease(Some(OLD_MESSAGE)).await;
        let mut events = turn_completion_events::subscribe_turn_completion_events(&rig.shared);
        rig.hold().await;

        step(BOUND).await;
        rig.kept().await;
        assert_eq!(capture.reads(), 1);
        step(LOOK).await;
        rig.kept().await;
        assert_eq!(capture.reads(), 2);
        step(LOOK).await;
        rig.accept(&mut events).await;
        assert_eq!(capture.reads(), 3);
        assert!(events.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn hold_bound_target_flicker_claude_post_completion_metadata_requires_current_end() {
        let _root = TestRuntimeRootGuard::with_isolated_config();
        let cases = [
            (
                "user",
                "{\"type\":\"user\",\"message\":{\"content\":\"new prompt\"}}\n",
            ),
            (
                "open tool",
                "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_fixture\",\"name\":\"Read\"}]}}\n",
            ),
            (
                "streaming",
                "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"not done\"}]}}\n",
            ),
            (
                "new permission boundary",
                "{\"type\":\"permission-mode\",\"mode\":\"default\"}\n",
            ),
            ("partial mode", "{\"type\":\"mode\",\"mode\":"),
            ("resume before new turn", ""),
        ];
        for (index, (case, suffix)) in cases.into_iter().enumerate() {
            let transcript = TranscriptRig::new();
            completed_transcript(&transcript, suffix);
            if case == "resume before new turn" {
                readiness::note_hook(
                    "claude",
                    &crate::services::claude_tui::hook_server::HookEventKind::SessionStart,
                    &transcript.session,
                    &json!({
                        "session_id": transcript.ctx.expected_native_session_id,
                        "transcript_path": transcript.path,
                        "source": "resume"
                    }),
                    Some(&transcript.ctx),
                    Some(chrono::Utc::now()),
                    false,
                );
                assert!(
                    transcript.ready(),
                    "resume admits input without a new completion"
                );
            }
            let rig = Rig::open(84_344 + index as u64, ProviderKind::Claude, None, true).await;
            let capture = capture(rig.channel.get(), &transcript);
            rig.lease(Some(OLD_MESSAGE)).await;
            let mut events = turn_completion_events::subscribe_turn_completion_events(&rig.shared);
            rig.hold().await;

            step(BOUND).await;
            step(RETRY).await;
            step(RETRY).await;
            rig.kept().await;
            assert_eq!(capture.reads(), 3, "{case}");
            assert!(events.try_recv().is_err(), "{case}");
        }
    }
}
mod restart_notice_tests {
    use super::{
        BOUND, CLAUDE_DRAFT, CLAUDE_IDLE, CLAUDE_MODAL, Capture, FRONT_MESSAGE, INPUT, Logs,
        OLD_MESSAGE, RETRY, Rig, Transcript, WitnessSample, step, three_looks, until, until_async,
    };
    use crate::config::TestRuntimeRootGuard;
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::turn_completion_events;
    use crate::services::provider::ProviderKind;
    use serenity::model::id::ChannelId;

    async fn notice_rows(
        pool: &sqlx::PgPool,
        channel: ChannelId,
    ) -> Vec<(i64, String, String, bool)> {
        sqlx::query_as(
            "SELECT id, reason_code, content, dedupe_key IS NOT NULL AND dedupe_expires_at IS NULL
             FROM message_outbox WHERE target = $1
             AND reason_code IN ('hold_bound.waiting', 'hold_bound.released') ORDER BY id",
        )
        .bind(format!("channel:{channel}"))
        .fetch_all(pool)
        .await
        .unwrap()
    }

    mod native_control {
        use super::*;
        use crate::services::discord::turn_finalizer::{
            native_effects::NativeEffectPorts,
            native_prepare::fixtures,
            operator_release::{self, HOLD_BOUND_COMMIT_INTERRUPT, ReleaseRequest},
        };
        use crate::services::discord::{hold_bound, inflight, runtime_store};
        use crate::services::provider::CancelToken;
        use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;
        use crate::services::turn_orchestrator::native_settlement::{AttemptId, Disposition};
        use serde_json::json;
        use std::sync::Arc;

        fn shared(
            pool: &sqlx::PgPool,
            generation: u64,
            token: Option<&str>,
        ) -> Arc<super::super::SharedData> {
            let mut shared =
                super::super::make_shared_data_for_tests_with_storage(Some(pool.clone()));
            let data = Arc::get_mut(&mut shared).unwrap();
            data.restart.current_generation = generation;
            data.provider = ProviderKind::Claude;
            if let Some(token) = token {
                data.token_hash = token.into();
            }
            fixtures::activate(&shared, &runtime_store::agentdesk_root().unwrap());
            shared
        }

        async fn install(rig: &Rig, message: u64, front: bool) -> AttemptId {
            let root = runtime_store::runtime_root().unwrap();
            let fixture = Fixture::at_namespace(
                root.join(format!("hold-bound-fixture-{}.json", rig.channel)),
                rig.channel.get(),
                message,
                true,
                json!({"host":"herdr", "owner":"fixture-pane", "root":"/fixture",
                    "execution_nonce":"incarnation-1"}),
                &format!("claude/{}", rig.shared.token_hash),
            );
            let episode = fixture.ticket.owning_episode.as_ref().unwrap();
            let actor = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
                episode.turn_nonce.clone(),
            )));
            rig.lease_with_token(Some(message), actor).await;
            let source = fixture.ticket.source.as_ref().unwrap();
            let mut row = rig.row().unwrap();
            row.born_generation = episode.generation;
            row.session_id = Some(source.session_id.clone());
            row.output_path = Some(source.transcript.display().to_string());
            row.hosted_execution_nonce = Some("incarnation-1".into());
            inflight::save_inflight_state(&row).unwrap();
            let id = fixtures::keyed(
                &rig.shared,
                &fixture.ticket,
                &format!("hold-bound-{message}"),
            )
            .await;
            if front {
                rig.admit_front().await;
            }
            id
        }

        async fn interrupt_commit(rig: &Rig, attempt: &AttemptId, logs: &Logs) {
            tokio::time::pause();
            rig.hold().await;
            HOLD_BOUND_COMMIT_INTERRUPT.with(|slot| slot.set(Some(rig.channel.get())));
            step(BOUND).await;
            three_looks().await;
            until(
                || {
                    logs.read()
                        .contains("hold-bound commit interrupted after control admission")
                },
                "the durable admission did not reach the interrupted commit",
            )
            .await;
            let owner = rig
                .shared
                .restart
                .native_channel_owners
                .get()
                .unwrap()
                .existing(rig.channel.get())
                .await
                .unwrap()
                .unwrap();
            let state = owner.lock().await;
            let saved = state.settlement().attempt(attempt).unwrap();
            assert_eq!(
                saved.phase.outcome().unwrap().disposition,
                Disposition::OperatorReleased
            );
            assert!(
                state
                    .settlement()
                    .pending_effects()
                    .any(|(id, _)| id == attempt)
            );
            drop(state);
            let dir = crate::services::discord::queue_io::retained_notice::hold_bound_notice_dir(
                "claude",
                &rig.shared.token_hash,
            )
            .unwrap();
            let files = std::fs::read_dir(dir)
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(
                files
                    .iter()
                    .filter(|f| f.path().extension().is_some_and(|ext| ext == "pending"))
                    .count(),
                1
            );
            assert!(!files.iter().any(|f| {
                f.path()
                    .extension()
                    .is_some_and(|ext| ext == "released" || ext == "json")
            }));
            assert!(rig.row().is_some() && rig.mailbox.has_active_turn().await.unwrap());
            assert_eq!(rig.delivered(), 0);
            tokio::time::resume();
        }

        async fn replay(rig: &Rig, attempt: &AttemptId) {
            let owners = rig.shared.restart.native_channel_owners.get().unwrap();
            let owner = owners.existing(rig.channel.get()).await.unwrap().unwrap();
            assert!(
                NativeEffectPorts::new(&rig.shared)
                    .drive(&owner, attempt)
                    .await
                    .unwrap()
            );
        }

        fn runtime() -> tokio::runtime::Runtime {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
        }

        #[test]
        fn hold_bound_native_boot_uses_original_namespace_across_runtimes_pg() {
            let _root = TestRuntimeRootGuard::with_isolated_config();
            let channel = 84_349;
            let _capture = Capture::new(channel, WitnessSample::at("herdr", CLAUDE_IDLE));
            let logs = Logs::default();
            let _dispatch = tracing::dispatcher::set_default(&logs.dispatch());
            let (db, attempt) = runtime().block_on(async {
                let db = TestPostgresDb::create().await;
                let pool = db.connect_and_migrate().await;
                let rig =
                    Rig::open_on(channel, ProviderKind::Claude, shared(&pool, 1, None), false)
                        .await;
                let attempt = install(&rig, OLD_MESSAGE, true).await;
                interrupt_commit(&rig, &attempt, &logs).await;
                assert!(notice_rows(&pool, rig.channel).await.is_empty());
                pool.close().await;
                (db, attempt)
            });
            runtime().block_on(async {
                let pool = db.connect_and_migrate().await;
                {
                    let other = shared(&pool, 2, Some("other-claude-token"));
                    let owners = other.restart.native_channel_owners.get().unwrap();
                    assert!(!owners.knows(channel));
                    assert!(notice_rows(&pool, ChannelId::new(channel)).await.is_empty());
                    assert!(
                        inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel)
                            .is_some()
                    );
                }
                let rig =
                    Rig::open_on(channel, ProviderKind::Claude, shared(&pool, 2, None), false)
                        .await;
                replay(&rig, &attempt).await;
                assert!(rig.row().is_none());
                hold_bound::spawn_notice_recovery(&rig.shared, &rig.provider);
                until_async(
                    || async { !notice_rows(&pool, rig.channel).await.is_empty() },
                    "original namespace must publish its hold-bound notice",
                )
                .await;
                let rows = notice_rows(&pool, rig.channel).await;
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].1, "hold_bound.released");
                assert!(rows[0].2.contains(INPUT) && rows[0].3);
                replay(&rig, &attempt).await;
                assert_eq!(notice_rows(&pool, rig.channel).await, rows);
                pool.close().await;
                db.drop().await;
            });
        }

        #[test]
        fn hold_bound_native_control_recovers_notice_after_release_commit_interruption_pg() {
            let _root = TestRuntimeRootGuard::with_isolated_config();
            let channel = 84_347;
            let ordinary_channel = 84_348;
            let _capture = Capture::new(channel, WitnessSample::at("herdr", CLAUDE_IDLE));
            let logs = Logs::default();
            let _dispatch = tracing::dispatcher::set_default(&logs.dispatch());
            let (db, attempt) = runtime().block_on(async {
                let db = TestPostgresDb::create().await;
                let pool = db.connect_and_migrate().await;
                let rig =
                    Rig::open_on(channel, ProviderKind::Claude, shared(&pool, 1, None), false)
                        .await;
                let attempt = install(&rig, OLD_MESSAGE, true).await;
                let ordinary = Rig::open_on(
                    ordinary_channel,
                    ProviderKind::Claude,
                    rig.shared.clone(),
                    false,
                )
                .await;
                install(&ordinary, OLD_MESSAGE + 2, false).await;
                let expected = operator_release::identity(
                    &ordinary.shared,
                    &ordinary.provider,
                    ordinary.channel,
                )
                .await
                .unwrap()
                .unwrap();
                let result = operator_release::release_on(
                    &ordinary.shared,
                    &ordinary.provider,
                    ordinary.channel,
                    ReleaseRequest {
                        expected,
                        reason: "ordinary operator release".into(),
                    },
                )
                .await
                .unwrap();
                assert_eq!(result["released"], true);
                interrupt_commit(&rig, &attempt, &logs).await;
                assert!(notice_rows(&pool, rig.channel).await.is_empty());
                pool.close().await;
                (db, attempt)
            });
            runtime().block_on(async {
                let pool = db.connect_and_migrate().await;
                let rig =
                    Rig::open_on(channel, ProviderKind::Claude, shared(&pool, 2, None), false)
                        .await;
                let mut events =
                    turn_completion_events::subscribe_turn_completion_events(&rig.shared);
                replay(&rig, &attempt).await;
                assert!(rig.row().is_none());
                assert!(!rig.mailbox.has_active_turn().await.unwrap());
                let wakes: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
                    .filter(|event| event.channel_id == rig.channel)
                    .map(|event| (event.phase, event.turn_id))
                    .collect();
                assert_eq!(
                    wakes,
                    [(
                        super::super::TurnCompletionPhase::QueueEligible,
                        Some(OLD_MESSAGE)
                    )]
                );
                super::super::drive::wake(rig.drive.clone());
                rig.assert_delivered().await;
                hold_bound::spawn_notice_recovery(&rig.shared, &rig.provider);
                until_async(
                    || async { !notice_rows(&pool, rig.channel).await.is_empty() },
                    "native control restart lost the hold-bound release notice",
                )
                .await;
                let rows = notice_rows(&pool, rig.channel).await;
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].1, "hold_bound.released");
                assert!(rows[0].2.contains(INPUT) && rows[0].3);
                replay(&rig, &attempt).await;
                assert!(events.try_recv().is_err());
                assert_eq!(rig.delivered(), 1);
                assert_eq!(notice_rows(&pool, rig.channel).await, rows);
                assert!(
                    notice_rows(&pool, ChannelId::new(ordinary_channel))
                        .await
                        .is_empty()
                );
                pool.close().await;
                db.drop().await;
            });
        }
    }

    #[test]
    fn hold_bound_target_incident_herdr_retries_released_notice_after_restart_pg() {
        let _root = TestRuntimeRootGuard::with_isolated_config();
        let channel = 84_345;
        let capture = Capture::new(channel, WitnessSample::at("herdr", CLAUDE_IDLE));
        let logs = Logs::default();
        let _dispatch = tracing::dispatcher::set_default(&logs.dispatch());
        let runtime = || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
        };

        let db = runtime().block_on(async {
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            sqlx::query(
                "ALTER TABLE message_outbox ADD CONSTRAINT reject_hold_bound_release
                 CHECK (reason_code IS DISTINCT FROM 'hold_bound.released')",
            )
            .execute(&pool)
            .await
            .unwrap();
            let rig = Rig::open(channel, ProviderKind::Claude, Some(pool.clone()), true).await;
            rig.lease(Some(OLD_MESSAGE)).await;
            let mut events = turn_completion_events::subscribe_turn_completion_events(&rig.shared);

            tokio::time::pause();
            rig.hold().await;
            step(BOUND).await;
            three_looks().await;
            rig.accept(&mut events).await;
            tokio::time::resume();

            until(
                || logs.read().contains("reject_hold_bound_release"),
                "the outbox did not reject the first release notice",
            )
            .await;
            assert!(notice_rows(&pool, rig.channel).await.is_empty());
            assert!(events.try_recv().is_err());
            pool.close().await;
            db
        });

        runtime().block_on(async {
            let pool = db.connect_and_migrate().await;
            let rig = Rig::open(channel, ProviderKind::Claude, Some(pool.clone()), false).await;
            let successor_message = FRONT_MESSAGE + 1;
            let successor = rig.lease(Some(successor_message)).await;
            let before = serde_json::to_value(rig.row()).unwrap();
            let mut events = turn_completion_events::subscribe_turn_completion_events(&rig.shared);
            sqlx::query("ALTER TABLE message_outbox DROP CONSTRAINT reject_hold_bound_release")
                .execute(&pool)
                .await
                .unwrap();

            crate::services::discord::hold_bound::spawn_notice_recovery(&rig.shared, &rig.provider);
            until_async(
                || async { !notice_rows(&pool, rig.channel).await.is_empty() },
                "the restarted runtime did not register the release notice",
            )
            .await;

            let rows = notice_rows(&pool, rig.channel).await;
            assert_eq!(rows.len(), 1, "{rows:?}");
            assert_eq!(rows[0].1, "hold_bound.released");
            assert!(rows[0].2.contains(INPUT), "{rows:?}");
            assert!(rows[0].3, "{rows:?}");
            let snapshot = rig.mailbox.snapshot().await;
            assert_eq!(
                snapshot.active_user_message_id.map(|id| id.get()),
                Some(successor_message)
            );
            assert!(successor.matches_episode_nonce(snapshot.active_turn_nonce.as_deref()));
            assert_eq!(serde_json::to_value(rig.row()).unwrap(), before);
            assert_eq!(snapshot.queue_depth(), 0);
            assert_eq!(rig.delivered(), 0);
            assert!(events.try_recv().is_err());
            assert_eq!(capture.reads(), 3);
            let trace = logs.read();
            assert_eq!(
                trace.matches("operator_turn_lease_released").count(),
                1,
                "{trace}"
            );
            pool.close().await;
            db.drop().await;
        });
    }

    #[test]
    fn hold_bound_target_incident_herdr_replays_notice_after_finalizer_ack_loss_pg() {
        use crate::services::discord::turn_finalizer::operator_release::OPERATOR_CLAIM_PAUSE;
        use std::sync::Arc;
        use std::time::Duration;
        use tokio::sync::Notify;

        let _root = TestRuntimeRootGuard::with_isolated_config();
        let channel = 84_346;
        let capture = Capture::new(channel, WitnessSample::at("herdr", CLAUDE_IDLE));
        let logs = Logs::default();
        let _dispatch = tracing::dispatcher::set_default(&logs.dispatch());
        let runtime = || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
        };

        let first = runtime();
        let db = first.block_on(async {
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            let rig = Rig::open(channel, ProviderKind::Claude, Some(pool.clone()), true).await;
            let barrier = Arc::new((Notify::new(), Notify::new()));
            rig.lease(Some(OLD_MESSAGE)).await;
            tokio::time::pause();
            rig.hold().await;
            OPERATOR_CLAIM_PAUSE.with(|slot| *slot.borrow_mut() = Some(barrier.clone()));
            step(BOUND).await;
            three_looks().await;
            let reached = tokio::time::timeout(Duration::from_secs(3), barrier.0.notified()).await;
            OPERATOR_CLAIM_PAUSE.with(|slot| *slot.borrow_mut() = None);
            reached.expect("the finalizer did not reach its post-cleanup barrier");
            assert!(!rig.mailbox.has_active_turn().await.unwrap());
            assert!(rig.row().is_none());
            assert_eq!(rig.mailbox.snapshot().await.queue_depth(), 1);
            assert_eq!(rig.delivered(), 0);
            tokio::time::resume();
            assert!(notice_rows(&pool, rig.channel).await.is_empty());
            assert!(!logs.read().contains("input_hold_bound_released"));
            pool.close().await;
            db
        });
        drop(first);

        runtime().block_on(async {
            let pool = db.connect_and_migrate().await;
            let rig = Rig::open(channel, ProviderKind::Claude, Some(pool.clone()), false).await;
            let mut events = turn_completion_events::subscribe_turn_completion_events(&rig.shared);
            super::drive::wake(rig.drive.clone());
            rig.assert_delivered().await;
            let successor_message = FRONT_MESSAGE + 1;
            let successor = rig.lease(Some(successor_message)).await;
            let before = serde_json::to_value(rig.row()).unwrap();

            crate::services::discord::hold_bound::spawn_notice_recovery(&rig.shared, &rig.provider);
            until_async(
                || async { !notice_rows(&pool, rig.channel).await.is_empty() },
                "the restarted runtime lost the release notice before finalizer ACK",
            )
            .await;

            let rows = notice_rows(&pool, rig.channel).await;
            assert_eq!(rows.len(), 1, "{rows:?}");
            assert_eq!(rows[0].1, "hold_bound.released");
            assert!(rows[0].2.contains(INPUT), "{rows:?}");
            assert!(rows[0].3, "{rows:?}");
            let snapshot = rig.mailbox.snapshot().await;
            assert_eq!(
                snapshot.active_user_message_id.map(|id| id.get()),
                Some(successor_message)
            );
            assert!(successor.matches_episode_nonce(snapshot.active_turn_nonce.as_deref()));
            assert_eq!(serde_json::to_value(rig.row()).unwrap(), before);
            assert_eq!(rig.delivered(), 1);
            assert_eq!(capture.reads(), 3);
            assert!(events.try_recv().is_err());
            assert!(!logs.read().contains("operator_turn_lease_released"));
            pool.close().await;
            db.drop().await;
        });
    }

    #[test]
    fn hold_bound_target_restart_waiting_notice_persistent_dedupe_pg() {
        let _root = TestRuntimeRootGuard::with_isolated_config();
        let channel = 84_342;
        let capture = Capture::new(
            channel,
            WitnessSample {
                transcript: Transcript::Open,
                ..WitnessSample::at("herdr", CLAUDE_DRAFT)
            },
        );
        let runtime = || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
        };

        let first = runtime();
        let (db, first_waiting) = first.block_on(async {
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            let rig = Rig::open(channel, ProviderKind::Claude, Some(pool.clone()), true).await;
            let logs = Logs::default();
            let _dispatch = tracing::dispatcher::set_default(&logs.dispatch());
            rig.lease(Some(OLD_MESSAGE)).await;

            tokio::time::pause();
            rig.hold().await;
            step(BOUND).await;
            rig.kept().await;
            assert_eq!(capture.reads(), 1);
            tokio::time::resume();

            until_async(
                || async {
                    !notice_rows(&pool, rig.channel).await.is_empty()
                        && logs.read().contains("input_hold_bound_waiting")
                },
                "the first waiting notice did not enqueue",
            )
            .await;
            let waiting = notice_rows(&pool, rig.channel).await;
            assert_eq!(waiting.len(), 1, "{waiting:?}");
            assert_eq!(waiting[0].1, "hold_bound.waiting");
            assert!(waiting[0].2.contains("작업 중"), "{waiting:?}");
            assert!(waiting[0].3, "{waiting:?}");
            drop(rig);
            pool.close().await;
            (db, waiting)
        });
        drop(first);

        capture.next([WitnessSample {
            transcript: Transcript::Open,
            ..WitnessSample::at("herdr", CLAUDE_MODAL)
        }]);
        runtime().block_on(async {
            let pool = db.connect_and_migrate().await;
            let rig = Rig::open(channel, ProviderKind::Claude, Some(pool.clone()), false).await;
            let logs = Logs::default();
            let _dispatch = tracing::dispatcher::set_default(&logs.dispatch());
            rig.lease(Some(OLD_MESSAGE)).await;
            let mut events = turn_completion_events::subscribe_turn_completion_events(&rig.shared);

            tokio::time::pause();
            rig.hold().await;
            step(BOUND).await;
            rig.kept().await;
            assert_eq!(capture.reads(), 2);
            tokio::time::resume();

            until_async(
                || async {
                    !notice_rows(&pool, rig.channel).await.is_empty()
                        && logs.read().lines().any(|line| {
                            line.contains("input_hold_bound_waiting") && line.contains("running")
                        })
                },
                "the restarted actor did not enqueue the running-turn waiting notice",
            )
            .await;
            assert_eq!(notice_rows(&pool, rig.channel).await, first_waiting);
            assert!(events.try_recv().is_err());

            capture.next([WitnessSample::at("herdr", CLAUDE_IDLE)]);
            tokio::time::pause();
            step(RETRY).await;
            three_looks().await;
            rig.accept(&mut events).await;
            assert_eq!(capture.reads(), 5);
            tokio::time::resume();

            until_async(
                || async { notice_rows(&pool, rig.channel).await.len() >= 2 },
                "the released notice did not enqueue",
            )
            .await;
            let rows = notice_rows(&pool, rig.channel).await;
            assert_eq!(rows.len(), 2, "{rows:?}");
            assert_eq!(rows[0], first_waiting[0]);
            assert_ne!(rows[1].0, rows[0].0);
            assert_eq!(rows[1].1, "hold_bound.released");
            assert!(rows[1].3, "{rows:?}");
            assert!(events.try_recv().is_err());
            drop(rig);
            pool.close().await;
            db.drop().await;
        });
    }
}

const BOUND: Duration = Duration::from_secs(180);
const LOOK: Duration = Duration::from_secs(2);
const RETRY: Duration = Duration::from_secs(30);
const OLD_MESSAGE: u64 = 41;
const FRONT_MESSAGE: u64 = 42;
const INPUT: &str = "queued original for this hold";
const CLAUDE_IDLE: &str = "Done\n\n────────────────────────────────────────────────────\n❯ \n────────────────────────────────────────────────────\n  🤖 Opus(H) │ 7% │ MCP: 2\n  ⏵⏵ bypass permissions on (shift+tab to cycle)";
const CLAUDE_DRAFT: &str = "Done\n\n────────────────────────────────────────────────────\n❯ unsent draft\n────────────────────────────────────────────────────\n  🤖 Opus(H) │ 7% │ MCP: 2\n  ⏵⏵ bypass permissions on (shift+tab to cycle)";
const CLAUDE_MODAL: &str = "Do you want to proceed?\n❯ 1. Yes\nEnter to confirm\n\n────────────────────────────────────────────────────\n❯ \n────────────────────────────────────────────────────\n  🤖 Opus(H) │ 7% │ MCP: 2\n  ⏵⏵ bypass permissions on (shift+tab to cycle)";
const CODEX_IDLE: &str = "\n› \n\n  90% context left\n";
const CODEX_IMAGE: &str = "Fixture output\n\n  [Image #1]\n\n› \n\n  90% context left\n";

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Transcript {
    Ended,
    Open,
    Unknown,
}

#[derive(Clone, Copy)]
pub(super) struct WitnessSample {
    pub(super) host: &'static str,
    pub(super) capture: Option<&'static str>,
    pub(super) transcript: Transcript,
}

impl WitnessSample {
    fn at(host: &'static str, capture: &'static str) -> Self {
        Self {
            host,
            capture: Some(capture),
            transcript: Transcript::Ended,
        }
    }
}

#[derive(Clone)]
pub(super) struct ClaudeSource {
    pub(super) session: String,
    pub(super) path: PathBuf,
}

struct Samples {
    last: WitnessSample,
    pending: VecDeque<WitnessSample>,
    reads: usize,
    claude_source: Option<ClaudeSource>,
}

static SAMPLES: LazyLock<Mutex<HashMap<u64, Samples>>> = LazyLock::new(Default::default);

pub(super) fn observation(channel: u64) -> Option<(WitnessSample, Option<ClaudeSource>)> {
    let mut all = SAMPLES.lock().unwrap();
    let samples = all.get_mut(&channel)?;
    if let Some(next) = samples.pending.pop_front() {
        samples.last = next;
    }
    samples.reads += 1;
    Some((samples.last, samples.claude_source.clone()))
}

struct Capture(u64);

impl Capture {
    fn new(channel: u64, first: WitnessSample) -> Self {
        assert!(
            SAMPLES
                .lock()
                .unwrap()
                .insert(
                    channel,
                    Samples {
                        last: first,
                        pending: VecDeque::new(),
                        reads: 0,
                        claude_source: None,
                    }
                )
                .is_none()
        );
        let (observed, source) = observation(channel).unwrap();
        assert_eq!(observed.host, first.host);
        assert_eq!(observed.capture, first.capture);
        assert_eq!(observed.transcript, first.transcript);
        assert!(source.is_none());
        SAMPLES.lock().unwrap().get_mut(&channel).unwrap().reads = 0;
        Self(channel)
    }

    fn next(&self, samples: impl IntoIterator<Item = WitnessSample>) {
        SAMPLES.lock().unwrap().get_mut(&self.0).unwrap().pending = samples.into_iter().collect();
    }

    fn reads(&self) -> usize {
        SAMPLES.lock().unwrap()[&self.0].reads
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        SAMPLES.lock().unwrap().remove(&self.0);
    }
}

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Logs {
    fn read(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }

    fn dispatch(&self) -> tracing::Dispatch {
        let logs = self.clone();
        tracing::Dispatch::new(
            tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_writer(move || logs.clone())
                .finish(),
        )
    }
}

impl Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Rig {
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel: ChannelId,
    mailbox: ChannelMailboxHandle,
    drive: Arc<Drive>,
    sent: Arc<AtomicUsize>,
}

impl Rig {
    async fn open(
        number: u64,
        provider: ProviderKind,
        pool: Option<sqlx::PgPool>,
        admit: bool,
    ) -> Self {
        let shared = make_shared_data_for_tests_with_storage(pool);
        Self::open_on(number, provider, shared, admit).await
    }

    async fn open_on(
        number: u64,
        provider: ProviderKind,
        shared: Arc<SharedData>,
        admit: bool,
    ) -> Self {
        let channel = ChannelId::new(number);
        let mailbox = shared.mailbox(channel);
        if shared.restart.native_channel_owners.get().is_some() {
            let context = crate::services::discord::queue_dispatch::persistence_context(
                &shared, &provider, channel,
            );
            mailbox.v2_ensure_channel(&context, channel).await.unwrap();
        } else {
            let root =
                crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
            let file = root.join(format!("hold-bound/{number}.json"));
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            mailbox
                .v2_adopt(file, "hold-bound-fixture".into())
                .await
                .unwrap();
        }
        let sent = Arc::new(AtomicUsize::new(0));
        let idle = idle_handoff(mailbox.clone(), sent.clone(), number, provider.clone());
        let drive = owner_drive_for_test(
            (mailbox.clone(), None),
            (provider.clone(), number),
            idle,
            Some(shared.clone()),
        );
        let rig = Self {
            shared,
            provider,
            channel,
            mailbox,
            drive,
            sent,
        };
        if admit {
            rig.admit_front().await;
        }
        rig
    }

    async fn admit_front(&self) {
        let original: PendingQueueItem = serde_json::from_value(json!({
            "author_id": 7, "message_id": FRONT_MESSAGE, "channel_id": self.channel.get(),
            "source_message_ids": [FRONT_MESSAGE], "queued_generation": 1, "text": INPUT,
        }))
        .unwrap();
        self.mailbox
            .v2_admit_ticket(original, "hold-bound-input".into())
            .await
            .unwrap();
    }

    async fn lease(&self, message: Option<u64>) -> TurnKey {
        self.lease_with_token(message, Arc::new(CancelToken::new()))
            .await
    }

    async fn lease_with_token(&self, message: Option<u64>, token: Arc<CancelToken>) -> TurnKey {
        if let Some(message) = message {
            self.mailbox
                .restore_active_turn(token.clone(), UserId::new(7), MessageId::new(message))
                .await;
        } else {
            self.mailbox
                .recovery_kickoff(token.clone(), UserId::new(7), None)
                .await;
        }
        self.shared
            .restart
            .global_active
            .store(1, Ordering::Relaxed);
        let mut row = InflightTurnState::new(
            self.provider.clone(),
            self.channel.get(),
            None,
            7,
            message.unwrap_or(0),
            0,
            "previous turn".into(),
            Some("held-provider-session".into()),
            None,
            None,
            None,
            0,
        );
        row.turn_nonce = token.turn_nonce().map(str::to_owned);
        row.last_watcher_relayed_generation_mtime_ns = Some(123_456);
        inflight::save_inflight_state(&row).unwrap();
        TurnKey::new(
            self.channel,
            message.unwrap_or(0),
            self.shared.restart.current_generation,
        )
        .with_episode_nonce(token.turn_nonce())
    }

    fn row(&self) -> Option<InflightTurnState> {
        inflight::load_inflight_state_read_only(&self.provider, self.channel.get())
    }

    fn delivered(&self) -> usize {
        self.sent.load(Ordering::SeqCst)
    }

    async fn hold(&self) {
        let number = self.channel.get();
        let before = OwnerTurn::drive_results(number).len();
        drive::wake(self.drive.clone());
        until(
            || OwnerTurn::drive_results(number).len() > before,
            "the first handoff left its front",
        )
        .await;
        ready_tasks().await;
        assert_eq!(self.delivered(), 0);
        assert_eq!(self.mailbox.snapshot().await.queue_depth(), 1);
    }

    async fn kept(&self) {
        assert!(self.mailbox.has_active_turn().await.unwrap());
        assert!(self.row().is_some());
        assert_eq!(self.mailbox.snapshot().await.queue_depth(), 1);
        assert_eq!(self.delivered(), 0);
    }

    async fn accept(
        &self,
        events: &mut tokio::sync::broadcast::Receiver<turn_completion_events::TurnCompletionEvent>,
    ) {
        for phase in [
            TurnCompletionPhase::MailboxReleased,
            TurnCompletionPhase::QueueEligible,
        ] {
            let mut received = None;
            until(
                || {
                    received = events.try_recv().ok();
                    received.is_some()
                },
                "the hold bound did not publish a release",
            )
            .await;
            let event = received.unwrap();
            assert_eq!(event.channel_id, self.channel);
            assert_eq!(event.phase, phase);
            assert_eq!(event.turn_id, Some(OLD_MESSAGE));
        }
        assert!(!self.mailbox.has_active_turn().await.unwrap());
        assert!(self.row().is_none());
        drive::wake(self.drive.clone());
        self.assert_delivered().await;
    }

    async fn assert_delivered(&self) {
        until_async(
            || async { self.mailbox.try_snapshot().await.unwrap().v2_queue == Some((0, false)) },
            "the eligible front did not settle",
        )
        .await;
        assert_eq!(self.delivered(), 1);
    }
}

fn attempt(number: u64, provider: &ProviderKind) -> Value {
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    json!({"nonce": nonce, "provider": provider.as_str(),
        "target": {"host":"herdr","owner":format!("hold-bound-{number}"),"root":"/test",
            "execution_nonce":nonce},
        "source": {"kind":"pre_source","expected_session_id":null,
            "expected_transcript":null,"binding_watermark":null}})
}

fn idle_handoff(
    mailbox: ChannelMailboxHandle,
    sent: Arc<AtomicUsize>,
    number: u64,
    provider: ProviderKind,
) -> Handoff {
    Arc::new(move |front: Front| {
        let (mailbox, sent, provider) = (mailbox.clone(), sent.clone(), provider.clone());
        Box::pin(async move {
            let claim = drive::claim_turn(&mailbox, front.1.message_id, &front)
                .await?
                .ok_or("no granted front")?;
            let leaf: Leaf = Box::new(move |frame| {
                assert_eq!(frame, INPUT);
                sent.fetch_add(1, Ordering::SeqCst);
                Ok(Completion::Submitted)
            });
            let prepared = PreparedPayload {
                frame: front.1.text.clone(),
                sources: Vec::new(),
                attempt: attempt(number, &provider),
            };
            pump::submit_front(&mailbox, Some(claim), prepared, Arc::new(|| 10_000), leaf)
                .await?
                .for_handoff()
        })
    })
}

async fn ready_tasks() {
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
}

async fn until(mut ready: impl FnMut() -> bool, message: &str) {
    let end = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < end {
        if ready() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("{message}");
}

async fn until_async<F: Future<Output = bool>>(mut ready: impl FnMut() -> F, message: &str) {
    let end = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < end {
        if ready().await {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("{message}");
}

async fn step(duration: Duration) {
    tokio::time::advance(duration + Duration::from_millis(1)).await;
    ready_tasks().await;
}

async fn three_looks() {
    step(LOOK).await;
    step(LOOK).await;
}

async fn notices(pool: &sqlx::PgPool, channel: ChannelId) -> Vec<String> {
    sqlx::query_scalar("SELECT content FROM message_outbox WHERE target = $1 AND content LIKE '%3분 넘게 보류%' ORDER BY id")
        .bind(format!("channel:{channel}"))
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn wait_notice(pool: &sqlx::PgPool, channel: ChannelId) -> Vec<String> {
    let mut result = Vec::new();
    for _ in 0..32 {
        result = notices(pool, channel).await;
        if !result.is_empty() {
            break;
        }
    }
    assert_eq!(result.len(), 1, "{result:?}");
    assert!(result[0].contains(INPUT), "{result:?}");
    result
}

#[tokio::test]
async fn hold_bound_target_incident_herdr_idle_releases_once_and_notices_pg() {
    let _root = TestRuntimeRootGuard::with_isolated_config();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let rig = Rig::open(84_301, ProviderKind::Claude, Some(pool.clone()), true).await;
    let capture = Capture::new(rig.channel.get(), WitnessSample::at("herdr", CLAUDE_IDLE));
    let logs = Logs::default();
    let _dispatch = tracing::dispatcher::set_default(&logs.dispatch());
    rig.lease(Some(OLD_MESSAGE)).await;
    let mut events = turn_completion_events::subscribe_turn_completion_events(&rig.shared);

    tokio::time::pause();
    rig.hold().await;
    step(BOUND - Duration::from_secs(1)).await;
    rig.kept().await;
    assert_eq!(capture.reads(), 0);
    step(Duration::from_secs(1)).await;
    assert_eq!(capture.reads(), 1);
    step(LOOK).await;
    rig.kept().await;
    assert_eq!(capture.reads(), 2);
    step(LOOK).await;
    rig.accept(&mut events).await;
    assert_eq!(capture.reads(), 3);
    tokio::time::resume();

    let posts = wait_notice(&pool, rig.channel).await;
    assert!(posts[0].contains("남은 턴 기록을 정리한 뒤"), "{posts:?}");
    let trace = logs.read();
    assert_eq!(
        trace.matches("input_hold_bound_released").count(),
        1,
        "{trace}"
    );
    assert!(trace.contains("operator_released"), "{trace}");
    assert!(events.try_recv().is_err());
    drop(rig);
    drop(pool);
    db.drop().await;
}

async fn claude_waiting(channel: u64, sample: WitnessSample, reason: &str) {
    let _root = TestRuntimeRootGuard::with_isolated_config();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let rig = Rig::open(channel, ProviderKind::Claude, Some(pool.clone()), true).await;
    let capture = Capture::new(channel, sample);
    let logs = Logs::default();
    let _dispatch = tracing::dispatcher::set_default(&logs.dispatch());
    rig.lease(Some(OLD_MESSAGE)).await;

    tokio::time::pause();
    rig.hold().await;
    step(BOUND).await;
    until(|| capture.reads() == 1, "initial negative witness read").await;
    tokio::time::resume();
    let first = wait_notice(&pool, rig.channel).await;
    assert!(first[0].contains("3분 넘게 보류 중입니다"), "{first:?}");
    assert!(first[0].contains(reason), "{first:?}");

    tokio::time::pause();
    step(RETRY).await;
    until(|| capture.reads() >= 2, "negative witness was retried").await;
    step(RETRY).await;
    until(|| capture.reads() >= 3, "second negative retry").await;
    rig.kept().await;
    tokio::time::resume();
    assert_eq!(notices(&pool, rig.channel).await, first);
    let trace = logs.read();
    assert_eq!(
        trace.matches("input_hold_bound_waiting").count(),
        1,
        "{trace}"
    );
    assert_eq!(
        trace.matches("input_hold_bound_declined").count(),
        1,
        "{trace}"
    );
    assert!(!trace.contains("input_hold_bound_released"), "{trace}");
    drop(rig);
    drop(pool);
    db.drop().await;
}

#[tokio::test]
async fn hold_bound_target_running_idle_screen_open_transcript_notices_once_pg() {
    claude_waiting(
        84_304,
        WitnessSample {
            transcript: Transcript::Open,
            ..WitnessSample::at("herdr", CLAUDE_IDLE)
        },
        "작업 중",
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn hold_bound_remaining_lease_alarms_and_stops_retrying_without_ownership_proof() {
    crate::logging::test_capture::pin_callsite_interest();
    let _root = TestRuntimeRootGuard::with_isolated_config();
    let rig = Rig::open(84_343, ProviderKind::Claude, None, true).await;
    let capture = Capture::new(
        rig.channel.get(),
        WitnessSample {
            transcript: Transcript::Unknown,
            ..WitnessSample::at("herdr", CLAUDE_DRAFT)
        },
    );
    let logs = Logs::default();
    let _dispatch = tracing::dispatcher::set_default(&logs.dispatch());
    rig.lease(Some(OLD_MESSAGE)).await;
    let mut events = turn_completion_events::subscribe_turn_completion_events(&rig.shared);

    rig.hold().await;
    step(BOUND).await;
    until(
        || capture.reads() == 1,
        "first read evaluated the held lease",
    )
    .await;
    let cap = Duration::from_secs(600);
    step(cap - BOUND).await;
    until(
        || logs.read().contains("input_hold_bound_retry_cap"),
        "lease hold exhausted its budget",
    )
    .await;
    rig.kept().await;
    assert_eq!(capture.reads(), 1);
    step(RETRY * 2).await;
    drive::wake(rig.drive.clone());
    ready_tasks().await;
    assert_eq!(
        capture.reads(),
        1,
        "same source cannot reopen the automatic lease probe"
    );
    assert!(events.try_recv().is_err());
    assert_eq!(logs.read().matches("input_hold_bound_retry_cap").count(), 1);
}

#[tokio::test(start_paused = true)]
async fn hold_bound_target_ended_transcript_releases_with_unread_or_missing_capture() {
    let _root = TestRuntimeRootGuard::with_isolated_config();
    let cases = [
        (84_311, ProviderKind::Claude, "herdr", None),
        (
            84_312,
            ProviderKind::Claude,
            "tmux",
            Some("unrecognized status"),
        ),
        (84_313, ProviderKind::Codex, "herdr", Some(CODEX_IMAGE)),
        (84_314, ProviderKind::Codex, "tmux", None),
    ];
    for (channel, provider, host, body) in cases {
        let rig = Rig::open(channel, provider, None, true).await;
        let capture = Capture::new(
            channel,
            WitnessSample {
                capture: body,
                ..WitnessSample::at(host, CODEX_IDLE)
            },
        );
        rig.lease(Some(OLD_MESSAGE)).await;
        let mut events = turn_completion_events::subscribe_turn_completion_events(&rig.shared);
        rig.hold().await;
        step(BOUND).await;
        three_looks().await;
        rig.accept(&mut events).await;
        assert_eq!(capture.reads(), 3, "{host}");
    }
}

#[tokio::test(start_paused = true)]
async fn hold_bound_mut_no_dedupe_queue_eligible_and_held_watch_deliver_once() {
    use crate::services::claude_tui::busy_inject::Screen;

    let _root = TestRuntimeRootGuard::with_isolated_config();
    let rig = Rig::open(84_320, ProviderKind::Claude, None, true).await;
    let _capture = Capture::new(rig.channel.get(), WitnessSample::at("herdr", CLAUDE_IDLE));
    rig.lease(Some(OLD_MESSAGE)).await;
    let mut events = turn_completion_events::subscribe_turn_completion_events(&rig.shared);
    rig.hold().await;
    step(BOUND).await;
    step(LOOK).await;

    // Start both wake sources at the last read. The held probe's readiness is released
    // only after the actor actually publishes QueueEligible.
    let (release, wait) = std::sync::mpsc::channel();
    let (entered, entering) = std::sync::mpsc::channel();
    held_watch::arm(
        rig.channel.get(),
        Box::new(move || {
            entered.send(()).unwrap();
            crate::test_support::wait::recv_within(&wait, Duration::from_secs(5));
            Screen::Ready
        }),
    );
    let (_, observed) = held_watch::watch_observed(rig.drive.clone(), FRONT_MESSAGE);
    ready_tasks().await;
    step(LOOK).await;
    until(
        || entering.try_recv().is_ok(),
        "held watch did not read at the deadline",
    )
    .await;
    let mut completed = Vec::new();
    until(
        || {
            while let Ok(event) = events.try_recv() {
                completed.push(event);
            }
            completed.len() == 2
        },
        "CAS did not publish QueueEligible",
    )
    .await;
    assert_eq!(completed[1].phase, TurnCompletionPhase::QueueEligible);
    release.send(()).unwrap();
    let observed = observed.await.unwrap();
    assert_eq!(observed.verdict, held_watch::Verdict::Wake);
    drive::wake(rig.drive.clone());
    rig.assert_delivered().await;
    ready_tasks().await;
    assert_eq!(rig.delivered(), 1);
    assert!(events.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn hold_bound_mut_no_dedupe_attempted_head_never_releases_the_lease() {
    let _root = TestRuntimeRootGuard::with_isolated_config();
    let rig = Rig::open(84_321, ProviderKind::Claude, None, true).await;
    let capture = Capture::new(rig.channel.get(), WitnessSample::at("herdr", CLAUDE_IDLE));
    let original = rig.lease(Some(OLD_MESSAGE)).await;
    rig.hold().await;

    let prepared = attempt(rig.channel.get(), &rig.provider);
    rig.mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            let attempt = serde_json::from_value(prepared).map_err(|e| e.to_string())?;
            owner.reserve_unit(attempt, |item| Some((String::new(), item.text.clone())))?;
            Ok(())
        })
        .await
        .unwrap();

    step(BOUND).await;
    three_looks().await;
    let snapshot = rig.mailbox.try_snapshot().await.unwrap();
    assert!(snapshot.cancel_token.is_some());
    assert_eq!(snapshot.v2_queue, Some((0, true)));
    assert!(original.matches_episode_nonce(rig.row().unwrap().turn_nonce.as_deref()));
    assert_eq!(rig.delivered(), 0);
    assert_eq!(capture.reads(), 0);
    let queue = rig
        .mailbox
        .v2_request(|slot| slot.as_ref().unwrap().json())
        .await
        .unwrap();
    assert_eq!(
        queue["head_injection"]["identity"]["primary"], FRONT_MESSAGE,
        "{queue}"
    );
}

#[test]
fn hold_bound_target_restart_reopens_the_clock_from_zero() {
    let _root = TestRuntimeRootGuard::with_isolated_config();
    let channel = 84_322;
    let capture = Capture::new(channel, WitnessSample::at("herdr", CLAUDE_IDLE));
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap()
    };

    let first = runtime();
    first.block_on(async {
        let rig = Rig::open(channel, ProviderKind::Claude, None, true).await;
        rig.lease(Some(OLD_MESSAGE)).await;
        rig.hold().await;
        step(BOUND - Duration::from_secs(1)).await;
        rig.kept().await;
        assert_eq!(capture.reads(), 0);
    });
    drop(first);

    runtime().block_on(async {
        let rig = Rig::open(channel, ProviderKind::Claude, None, false).await;
        rig.lease(Some(OLD_MESSAGE)).await;
        let mut events = turn_completion_events::subscribe_turn_completion_events(&rig.shared);
        rig.hold().await;
        step(BOUND - Duration::from_secs(1)).await;
        rig.kept().await;
        assert_eq!(capture.reads(), 0);
        step(Duration::from_secs(1)).await;
        three_looks().await;
        rig.accept(&mut events).await;
        assert_eq!(capture.reads(), 3);
    });
}

#[tokio::test(start_paused = true)]
async fn hold_bound_target_flicker_each_unknown_requires_three_new_idle_reads() {
    let _root = TestRuntimeRootGuard::with_isolated_config();
    let idle = WitnessSample::at("tmux", CODEX_IDLE);
    for (number, unknown) in [(
        84_331,
        WitnessSample {
            transcript: Transcript::Unknown,
            ..idle
        },
    )] {
        let rig = Rig::open(number, ProviderKind::Codex, None, true).await;
        let capture = Capture::new(number, idle);
        capture.next([idle, unknown, idle, idle, idle]);
        rig.lease(Some(OLD_MESSAGE)).await;
        let mut events = turn_completion_events::subscribe_turn_completion_events(&rig.shared);
        rig.hold().await;

        step(BOUND).await;
        step(LOOK).await;
        rig.kept().await;
        assert_eq!(capture.reads(), 2);
        step(RETRY).await;
        step(LOOK).await;
        rig.kept().await;
        assert_eq!(capture.reads(), 4);
        assert!(events.try_recv().is_err());
        step(LOOK).await;
        rig.accept(&mut events).await;
        assert_eq!(capture.reads(), 5);
    }
}

#[tokio::test(start_paused = true)]
async fn hold_bound_target_late_terminal_cannot_relay_or_clear_the_successor() {
    let _root = TestRuntimeRootGuard::with_isolated_config();
    let rig = Rig::open(84_340, ProviderKind::Claude, None, true).await;
    let _capture = Capture::new(rig.channel.get(), WitnessSample::at("herdr", CLAUDE_IDLE));
    let old = rig.lease(Some(OLD_MESSAGE)).await;
    rig.shared.turn_finalizer.register_start(
        old,
        rig.provider.clone(),
        RelayOwnerKind::Watcher,
        &rig.shared,
    );
    let mut events = turn_completion_events::subscribe_turn_completion_events(&rig.shared);
    rig.hold().await;
    step(BOUND).await;
    three_looks().await;
    rig.accept(&mut events).await;

    // A fresh execution can retain the message id while changing its nonce.
    let successor = rig.lease(Some(OLD_MESSAGE)).await;
    rig.shared.turn_finalizer.register_start(
        successor,
        rig.provider.clone(),
        RelayOwnerKind::Watcher,
        &rig.shared,
    );
    let new = rig.mailbox.snapshot().await.cancel_token.unwrap();
    let mut old_other_key = old;
    old_other_key.generation += 1;
    for key in [old, old_other_key] {
        let outcome = rig
            .shared
            .turn_finalizer
            .submit_terminal(
                key,
                rig.provider.clone(),
                TerminalEvent::Complete,
                FinalizeContext::bridge(),
                rig.shared.clone(),
            )
            .await;
        assert!(matches!(outcome, FinalizeOutcome::AlreadyFinalized));
        let live = rig.mailbox.snapshot().await.cancel_token.unwrap();
        assert!(Arc::ptr_eq(&live, &new));
        let row = rig.row().unwrap();
        assert!(successor.matches_episode_nonce(row.turn_nonce.as_deref()));
        assert_eq!(row.last_watcher_relayed_generation_mtime_ns, Some(123_456));
        assert!(!row.terminal_delivery_committed);
        assert!(events.try_recv().is_err());
        assert_eq!(rig.delivered(), 1);
    }
}

#[tokio::test]
async fn hold_bound_target_incident_unbound_lease_declines_with_one_notice_pg() {
    let _root = TestRuntimeRootGuard::with_isolated_config();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let rig = Rig::open(84_341, ProviderKind::Claude, Some(pool.clone()), true).await;
    let capture = Capture::new(rig.channel.get(), WitnessSample::at("herdr", CLAUDE_IDLE));
    let logs = Logs::default();
    let _dispatch = tracing::dispatcher::set_default(&logs.dispatch());
    rig.lease(None).await;
    let mut events = turn_completion_events::subscribe_turn_completion_events(&rig.shared);

    tokio::time::pause();
    rig.hold().await;
    step(BOUND).await;
    three_looks().await;
    rig.kept().await;
    assert_eq!(capture.reads(), 0);
    assert!(events.try_recv().is_err());
    tokio::time::resume();

    let posts = wait_notice(&pool, rig.channel).await;
    assert!(posts[0].contains("3분 넘게 보류 중입니다"), "{posts:?}");
    let trace = logs.read();
    assert_eq!(
        trace.matches("input_hold_bound_declined").count(),
        1,
        "{trace}"
    );
    assert!(trace.contains("unbound_message_identity"), "{trace}");
    assert_eq!(
        trace.matches("input_hold_bound_waiting").count(),
        1,
        "{trace}"
    );
    drop(rig);
    drop(pool);
    db.drop().await;
}

mod closed_episode {
    use super::*;
    use crate::services::discord::hold_bound::{self, Decline, HoldWitness};
    use crate::services::discord::turn_lease::LeaseIdentity;
    use crate::services::turn_orchestrator::QueuePersistenceContext;
    use tokio::sync::Notify;

    #[tokio::test(start_paused = true)]
    async fn hold_bound_closed_proof_does_not_stage_operator_notice_and_legacy_rechecks_lease_after_last_look()
     {
        let _root = TestRuntimeRootGuard::with_isolated_config();
        for (channel, swap) in [(84_354, false), (84_355, true)] {
            let rig = Rig::open(channel, ProviderKind::Claude, None, true).await;
            rig.lease(Some(OLD_MESSAGE)).await;
            rig.hold().await;
            let hold =
                hold_bound::with_drive_clock(&rig.drive, |clock| Some(clock.hold.clone())).unwrap();
            let reads = Arc::new(AtomicUsize::new(0));
            let finish_read = Arc::new(Notify::new());
            let task = tokio::spawn({
                let (state, reads, finish_read) =
                    (rig.shared.clone(), reads.clone(), finish_read.clone());
                async move {
                    let id = ChannelId::new(channel);
                    let mailbox = state.mailbox(id);
                    let (state, reads, finish_read) = (&state, &reads, &finish_read);
                    hold_bound::release_with(
                        state,
                        channel,
                        &hold,
                        |old| async move {
                            assert!(
                                state
                                    .session_transition_locks
                                    .lock(id)
                                    .try_lock_owned()
                                    .is_ok()
                            );
                            let sample = reads.fetch_add(1, Ordering::SeqCst) + 1;
                            if sample == 3 {
                                finish_read.notified().await;
                            }
                            Ok(if swap {
                                HoldWitness::Legacy("herdr")
                            } else {
                                HoldWitness::Closed(old)
                            })
                        },
                        |lease, expected: LeaseIdentity| async move {
                            assert!(!swap);
                            assert!(lease.matches(state.as_ref(), id));
                            assert!(
                                state
                                    .session_transition_locks
                                    .lock(id)
                                    .try_lock_owned()
                                    .is_err()
                            );
                            let actor = mailbox.snapshot().await.cancel_token.unwrap();
                            mailbox
                                .release_turn_lease_if_matches(
                                    actor,
                                    MessageId::new(expected.user_message_id),
                                    expected.turn_nonce,
                                    std::time::Instant::now(),
                                    QueuePersistenceContext::new(
                                        &ProviderKind::Claude,
                                        &state.token_hash,
                                        None,
                                    ),
                                    None,
                                )
                                .await
                                .removed_token
                                .is_some()
                        },
                    )
                    .await
                }
            });
            until(|| reads.load(Ordering::SeqCst) == 1, "first sample").await;
            step(LOOK).await;
            until(|| reads.load(Ordering::SeqCst) == 2, "second sample").await;
            step(LOOK).await;
            until(|| reads.load(Ordering::SeqCst) == 3, "last sample").await;
            let successor = if swap {
                rig.lease(Some(OLD_MESSAGE)).await;
                rig.mailbox.snapshot().await.cancel_token
            } else {
                None
            };
            finish_read.notify_one();
            let result = task.await.unwrap();
            if let Some(next) = successor {
                assert!(matches!(result, Err(Decline::Reset("lease_changed"))));
                let slot = rig.mailbox.snapshot().await;
                assert!(Arc::ptr_eq(&next, slot.cancel_token.as_ref().unwrap()));
                assert!(rig.row().is_some());
            } else {
                assert!(matches!(
                    result,
                    Ok((_, "herdr", "verified_closed_episode"))
                ));
                assert!(!rig.mailbox.has_active_turn().await.unwrap());
            }
            let notice =
                crate::services::discord::queue_io::retained_notice::hold_bound_notice_dir(
                    "claude",
                    &rig.shared.token_hash,
                )
                .unwrap();
            assert!(!notice.exists());
            assert_eq!(rig.mailbox.snapshot().await.queue_depth(), 1);
        }
    }
}
