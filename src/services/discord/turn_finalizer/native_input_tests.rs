use crate::services::discord::SharedData;
use crate::services::discord::turn_finalizer::TurnKey;
use crate::services::discord::turn_finalizer::test_support::native_turn::*;
use crate::services::provider::{CancelToken, ProviderKind};
use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
use poise::serenity_prelude::ChannelId;
use std::sync::Arc;

use crate::services::tui_input::human_frame::history::v2::{
    native::Disposition, native_support::Fixture,
};
use crate::services::tui_o::shadow::{ShadowProvider, SourceBinding, SourceId};
use crate::services::tui_o::writer::input_facts::native::Observation;

fn b2b_batch(f: &Fixture) -> Observation {
    let source = f.ticket.source.as_ref().unwrap();
    let rows = [
        serde_json::json!({"type":"user","uuid":"own","sessionId":"native","message":{"content":"한국어 원본 입력"}}),
        serde_json::json!({"type":"system","subtype":"turn_duration"}),
    ];
    std::fs::write(
        &source.transcript,
        rows.iter().map(|r| format!("{r}\n")).collect::<String>(),
    )
    .unwrap();
    assert_eq!(
        f.history.receipt(
            "native-fixture",
            &f.ticket.key,
            (
                &source.transcript,
                0,
                "user",
                Some("own"),
                "한국어 원본 입력"
            )
        ),
        Some(true)
    );
    let binding = SourceBinding {
        channel_id: f.ticket.channel_id,
        provider: ShadowProvider::Claude,
        source: SourceId {
            session_id: source.session_id.clone(),
            path: source.transcript.clone(),
            dev: source.file[0],
            ino: source.file[1],
        },
    };
    let mut facts =
        crate::services::tui_o::writer::input_facts::InputFacts::open(binding.clone()).unwrap();
    facts.observe_native().unwrap();
    facts.poll(u64::MAX).unwrap();
    Observation {
        devices: Vec::new(),
        receipts: Vec::new(),
        running: Vec::new(),
        terminal: None,
        binding,
        generation: 3,
        binding_seq: 4,
        revision: 5,
        through: facts.observation_progress().0,
        registrations_fingerprint:
            crate::services::tui_o::writer::input_facts::native::registrations_fingerprint(
                &f.history.native_evidence_registrations_for_test().unwrap(),
            )
            .unwrap(),
        evidence: facts
            .native_evidence(&f.history.native_evidence_registrations_for_test().unwrap())
            .unwrap(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_8148_b2b2_registered_scope_defers_host_termination() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let dir = root.join("runtime");
    std::fs::create_dir_all(&dir).unwrap();
    let singleton = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let shared = r3_shared(&root, &singleton, None, 1);
    let channel = 8148965;
    let (_, id, attempt, key) = bound_fixture(&shared, &dir, channel).await;
    r3_keyed(&shared, channel, &id, &attempt).await;
    let mailbox = shared.mailbox(key.channel_id);
    let actor = mailbox.snapshot().await.cancel_token.unwrap();
    use crate::services::discord::session_termination::{
        TerminationResult, capture_turn, settle_captured,
    };
    for _ in 0..2 {
        let captured = capture_turn(&shared, &ProviderKind::Claude, key.channel_id)
            .await
            .unwrap();
        let outcome = settle_captured(&shared, &ProviderKind::Claude, captured).await;
        assert!(matches!(outcome, TerminationResult::Indeterminate(_)));
    }
    assert!(Arc::ptr_eq(
        mailbox.snapshot().await.cancel_token.as_ref().unwrap(),
        &actor
    ));
}

fn review_soft_input(id: u64) -> crate::services::turn_orchestrator::Intervention {
    crate::services::turn_orchestrator::pending_queue_item_to_intervention(
        serde_json::from_value(serde_json::json!({"author_id":7,"message_id":id,
            "source_message_ids":[id],"queued_generation":1,"text":"retained V2 input"}))
        .unwrap(),
        std::time::SystemTime::now(),
        std::time::Instant::now(),
    )
}

#[tokio::test]
async fn native_8148_review_v2_release_keeps_terminal_accounting() {
    use crate::services::discord::turn_completion_events;
    use crate::services::turn_orchestrator::test_support::admit_v2_fixture;
    use std::sync::atomic::Ordering;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = ChannelId::new(81489850);
    let shared = b2b_shared(None);
    use crate::services::discord::session_termination::{
        TerminationResult, capture_turn, settle_captured,
    };
    let provider = ProviderKind::Claude;
    let actor = Arc::new(CancelToken::new());
    assert!(
        crate::services::discord::mailbox_try_start_turn(
            &shared,
            channel,
            actor.clone(),
            serenity::model::id::UserId::new(7),
            serenity::model::id::MessageId::new(channel.get() + 1),
        )
        .await
    );
    crate::services::discord::bot_runtime::increment_global_active(
        &shared,
        "v2 settlement regression",
    );
    let first = capture_turn(&shared, &provider, channel).await.unwrap();
    let duplicate = capture_turn(&shared, &provider, channel).await.unwrap();
    let context = crate::services::discord::queue_persistence_context(&shared, &provider, channel);
    admit_v2_fixture(
        &shared.mailbox(channel),
        channel,
        review_soft_input(channel.get() + 2),
        &context,
    )
    .await
    .unwrap();
    assert_eq!(shared.mailbox(channel).snapshot().await.queue_depth(), 1);
    let mut events = turn_completion_events::subscribe_turn_completion_events(&shared);
    for (captured, expected) in [(first, (1, 1)), (duplicate, (0, 0))] {
        let outcome = await_within(settle_captured(&shared, &provider, captured), WAIT_CAP).await;
        assert_eq!(outcome, TerminationResult::Retired);
        let mut released = 0;
        let mut eligible = 0;
        while let Ok(event) = events.try_recv() {
            released += usize::from(
                event.phase == turn_completion_events::TurnCompletionPhase::MailboxReleased,
            );
            eligible += usize::from(event.queue_is_eligible());
        }
        assert_eq!((released, eligible), expected);
        assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
    }
    let snapshot = shared.mailbox(channel).snapshot().await;
    assert!(snapshot.cancel_token.is_none());
    assert_eq!(snapshot.queue_depth(), 1);
}

fn supply_rows(f: &Fixture, withdraw: bool, strict: bool) -> u64 {
    let text = "한국어 원본 입력";
    let mut rows =
        vec![serde_json::json!({"type":"queue-operation","operation":"enqueue","content":text})];
    if withdraw {
        rows.push(
            serde_json::json!({"type":"queue-operation","operation":"remove","content":text}),
        );
    } else {
        rows.extend([serde_json::json!({"type":"queue-operation","operation":"dequeue"}),serde_json::json!({"type":"user","uuid":"own","sessionId":"native","message":{"content":text}})]);
        rows.push(if strict {
            serde_json::json!({"type":"system","subtype":"turn_duration"})
        } else {
            serde_json::json!({"type":"Stop"})
        });
    }
    let own_end = rows.iter().map(|v| format!("{v}\n").len() as u64).sum();
    for i in 0..3 {
        rows.push(serde_json::json!({"type":"user","uuid":format!("external-{i}"),"sessionId":"native","origin":"human","promptSource":"typed","turnOrigin":"human","message":{"content":format!("external input {i}")}}));
        rows.push(serde_json::json!({"type":"system","subtype":"turn_duration"}));
    }
    std::fs::write(
        &f.ticket.source.as_ref().unwrap().transcript,
        rows.iter().map(|v| format!("{v}\n")).collect::<String>(),
    )
    .unwrap();
    own_end
}

#[tokio::test]
async fn native_8148_supply_stop_labels_do_not_close_the_prepared_input_pg() {
    use native_redesign_red::r3_poll;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let dir = root.join("runtime");
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let singleton = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let shared = r3_boot(&root, &singleton, &pool, 1);
    let channel = 81489874;
    let (fixture, id, key, turn) = bound_fixture(&shared, &dir, channel).await;
    r3_keyed(&shared, channel, &id, &key).await;
    let source = &fixture.ticket.source.as_ref().unwrap().transcript;
    let lines = std::fs::read_to_string(source).unwrap();
    let without_close = lines
        .lines()
        .filter(|line| !line.contains("turn_duration"))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(
        source,
        format!("{without_close}\n{{\"type\":\"Stop\"}}\n{{\"type\":\"Stop\"}}\n"),
    )
    .unwrap();
    let mut capture = SupplyCapture::new(&fixture, &dir.join("stop-labels"), true);
    r3_poll(&mut capture, &shared).await;
    let owner = r3_channel(&shared, channel).await;
    let state = owner.lock().await;
    let attempt = state.settlement().attempt(&id).unwrap();
    assert!(attempt.phase.unresolved());
    assert!(attempt.phase.outcome().is_none());
    drop(state);
    assert_eq!(
        shared
            .mailbox(turn.channel_id)
            .snapshot()
            .await
            .active_user_message_id
            .map(|id| id.get()),
        Some(turn.user_msg_id)
    );
    let completed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM turns WHERE turn_id=$1 AND terminal_outcome='completed'",
    )
    .bind(crate::db::turns::discord_turn_id(channel, turn.user_msg_id))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(completed, 0);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_receipt_actual_o_capture_settles_without_fixture_receipt_pg() {
    use native_redesign_red::deliver_fixture;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let dir = root.join("runtime");
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let singleton = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let shared = r3_boot(&root, &singleton, &pool, 1);
    for (channel, existing_receipt) in [(81489888, false), (81489889, true)] {
        let (fixture, id, key, turn) = bound_fixture(&shared, &dir, channel).await;
        r3_keyed(&shared, channel, &id, &key).await;
        let owner = r3_channel(&shared, channel).await;
        assert!(
            owner
                .lock()
                .await
                .settlement()
                .attempt(&id)
                .unwrap()
                .phase
                .receipts()
                .is_none()
        );
        if existing_receipt {
            let source = fixture.ticket.source.as_ref().unwrap();
            let bytes = std::fs::read(&source.transcript).unwrap();
            let end = bytes.iter().position(|byte| *byte == b'\n').unwrap() + 1;
            exact_member(&owner, &id, &fixture, end as u64, bytes.len() as u64).await;
        }
        let capture = SupplyCapture::new(
            &fixture,
            &dir.join(format!("writer-actual-receipt-{channel}")),
            true,
        );
        assert_eq!(deliver_fixture(&shared, capture, &id).await, Ok(true));
        let state = owner.lock().await;
        let attempt = state.settlement().attempt(&id).unwrap();
        assert_eq!(attempt.phase.receipts().unwrap().len(), 1);
        drop(state);
        let completed: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM turns WHERE turn_id=$1 AND terminal_outcome='completed'",
        )
        .bind(crate::db::turns::discord_turn_id(channel, turn.user_msg_id))
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(completed, 1);
    }
    pool.close().await;
    db.drop().await;
}

#[path = "native_completion_tests.rs"]
mod completion;
#[path = "native_terminal_tests.rs"]
mod terminal;

#[path = "native_receipt_tests.rs"]
mod native_receipt_tests;

#[path = "native_memo_port_tests.rs"]
mod memo_port;

mod native_redesign_red {
    use super::*;
    use crate::services::tui_input::human_frame::history::v2::Registry;
    use crate::services::tui_o::writer::binding::BindingEvent;
    use serde_json::{Value, json};
    use std::path::Path;

    const NS: &str = "native-fixture";

    fn attempt_input(dir: &Path, channel: u64, message: u64, execution: &str) -> Value {
        let transcript = dir.join(format!("{channel}-{message}-{execution}.jsonl"));
        if !transcript.exists() {
            std::fs::write(&transcript, "native input\n").unwrap();
        }
        json!({"identity":{"primary":message,"sources":[{"message_id":message,"queued_generation":1}]},
            "attempt":{"nonce":format!("attempt-{channel}-{message}-{execution}"),"provider":"claude",
                "target":{"host":"herdr_core","owner":"fixture-pane","execution_nonce":execution},
                "source":{"kind":"existing","session_id":"native","transcript":transcript,
                    "file":file_id(&transcript),"offset":0}},
            "original":{"author_id":7},"payload":{"frame":FRAME}})
    }

    pub(super) async fn deliver_fixture(
        shared: &Arc<SharedData>,
        mut capture: SupplyCapture,
        attempt: &R3Attempt,
    ) -> Result<bool, String> {
        use crate::services::turn_orchestrator::native_settlement::AttemptPhase;
        let channel = capture.writer.channel();
        let channel_id = ChannelId::new(channel);
        let generic = shared
            .mailbox(channel_id)
            .finish_turn(
                crate::services::discord::queue_dispatch::persistence_context(
                    shared,
                    &ProviderKind::Claude,
                    channel_id,
                ),
            )
            .await;
        assert!(generic.removed_token.is_none());
        assert!(generic.persistence_error.is_some());
        r3_poll(&mut capture, shared).await;
        let owner = r3_channel(shared, channel).await;
        if !owner
            .lock()
            .await
            .settlement()
            .attempt(attempt)
            .is_some_and(|input| matches!(input.phase, AttemptPhase::Retired { .. }))
        {
            return Err(format!("native effect receipt not retired for {channel}"));
        }
        publish(&mut capture).await?;
        Ok(true)
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ReceiptHistory {
        Startup,
        OtherIncarnation,
        Clear,
        StopWhilePending,
        ConfirmBeforeResolution,
        PromptReclaim,
    }

    fn receipt_history(case: ReceiptHistory, event: BindingEvent) -> Vec<BindingEvent> {
        use crate::services::tui_o::writer::binding::{
            BindingCause, BindingEvidence, BindingRecord, BindingTarget, bound_source,
        };
        use BindingCause::{Clear, SameSessionVerified, Startup, Unknown};
        use BindingTarget::Source;
        let source = bound_source(&event).unwrap();
        let row = |seq, record| BindingEvent {
            seq,
            record,
            ..event.clone()
        };
        let bound = |seq, old, new, cause, hook: &str| {
            row(
                seq,
                BindingRecord::Bound {
                    old,
                    new,
                    cause,
                    parent_hint: None,
                    evidence: BindingEvidence {
                        hook_event: hook.into(),
                        received_at: event.committed_at,
                        reclaims: hook == "user_prompt_submit",
                    },
                },
            )
        };
        let pending = |session: &str, path: &Path| BindingTarget::Pending {
            payload_session_id: session.into(),
            payload_transcript_path: path.into(),
        };
        let waiting = || pending(&source.session_id, &source.path);
        let start = |seq, old, new, cause| bound(seq, old, new, cause, "session_start");
        let resolved = |seq, resolves_seq| {
            row(
                seq,
                BindingRecord::Resolved {
                    resolves_seq,
                    source: source.clone(),
                },
            )
        };
        let repin = |seq, target: &SourceId, cause, hook| {
            bound(
                seq,
                Some(target.clone()),
                Source(target.clone()),
                cause,
                hook,
            )
        };
        let stop = |seq, target: &SourceId| repin(seq, target, SameSessionVerified, "stop");
        let other_path = source.path.with_extension("other.jsonl");
        match case {
            ReceiptHistory::Startup | ReceiptHistory::OtherIncarnation | ReceiptHistory::Clear => {
                let cause = if case == ReceiptHistory::Clear {
                    Clear
                } else {
                    Startup
                };
                let mut repinned = repin(3, source, cause, "session_start");
                if case == ReceiptHistory::OtherIncarnation {
                    repinned.execution_nonce = "other-incarnation".into();
                }
                vec![
                    start(1, None, waiting(), cause),
                    resolved(2, 1),
                    repinned,
                    stop(4, source),
                ]
            }
            ReceiptHistory::StopWhilePending | ReceiptHistory::PromptReclaim => {
                let last = if case == ReceiptHistory::PromptReclaim {
                    repin(3, source, Unknown, "user_prompt_submit")
                } else {
                    stop(3, source)
                };
                let next = pending("other", &other_path);
                vec![
                    start(1, None, Source(source.clone()), Startup),
                    start(2, Some(source.clone()), next, Clear),
                    last,
                ]
            }
            ReceiptHistory::ConfirmBeforeResolution => {
                std::fs::write(&other_path, []).unwrap();
                let [dev, ino] = file_id(&other_path);
                let other = SourceId {
                    session_id: "other".into(),
                    path: other_path,
                    dev,
                    ino,
                };
                vec![
                    start(1, None, Source(other.clone()), Startup),
                    start(2, Some(other.clone()), waiting(), Clear),
                    stop(3, &other),
                    resolved(4, 2),
                    stop(5, source),
                ]
            }
        }
    }

    #[tokio::test]
    async fn pending_native_turn_settles_after_same_file_session_start_and_stop_pg() {
        use sha2::Digest;

        let runtime = crate::config::TestRuntimeRootGuard::new();
        let root = runtime.path().canonicalize().unwrap();
        let dir = root.join("runtime");
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let singleton =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let shared = r3_boot(&root, &singleton, &pool, 1);
        let mut failures = Vec::new();
        for (channel, case) in [
            (9_054_301, ReceiptHistory::Startup),
            (9_054_302, ReceiptHistory::OtherIncarnation),
            (9_054_303, ReceiptHistory::StopWhilePending),
            (9_054_304, ReceiptHistory::ConfirmBeforeResolution),
            (9_054_305, ReceiptHistory::Clear),
            (9_054_306, ReceiptHistory::PromptReclaim),
        ] {
            let binding_seq = if case == ReceiptHistory::ConfirmBeforeResolution {
                2
            } else {
                1
            };
            let (fixture, id, key, turn) =
                bound_fixture_at(&shared, &dir, channel, binding_seq).await;
            r3_keyed(&shared, channel, &id, &key).await;
            assert!(!completed(&pool, &turn).await);
            let capture = SupplyCapture::resume_at_scope(
                &fixture.ticket,
                &dir.join(format!("receipt-source-refresh-{channel}")),
                true,
                (0, hex::encode(sha2::Sha256::digest(b""))),
                fixture.ticket.source.as_ref().unwrap().file[0],
                ("fixture-pane", "incarnation-1"),
                |event| receipt_history(case, event),
            );
            let result = deliver_fixture(&shared, capture, &id).await;
            let done = completed(&pool, &turn).await;
            let transcript: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM session_transcripts WHERE turn_id=$1)",
            )
            .bind(crate::db::turns::discord_turn_id(channel, turn.user_msg_id))
            .fetch_one(&pool)
            .await
            .unwrap();
            let accepted = case != ReceiptHistory::OtherIncarnation;
            let expected = if accepted {
                Ok(true)
            } else {
                Err(format!("native effect receipt not retired for {channel}"))
            };
            if result != expected || done != accepted || transcript != accepted {
                failures.push((case, result, done, transcript));
            }
        }
        pool.close().await;
        db.drop().await;
        assert!(
            failures.is_empty(),
            "(case, delivery, completed, transcript): {failures:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn r2_finalizer_db_wait_of_one_channel_holds_no_other_native_settlement_pg() {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let root = runtime.path().canonicalize().unwrap();
        let dir = root.join("runtime");
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let singleton =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let shared = r3_boot(&root, &singleton, &pool, 1);
        let mut work = Vec::new();
        for channel in 9_050_200..9_050_203 {
            let (fixture, id, key, turn) = bound_fixture(&shared, &dir, channel).await;
            r3_keyed(&shared, channel, &id, &key).await;
            let capture = SupplyCapture::new(&fixture, &dir.join(format!("r2-{channel}")), true);
            work.push((turn, (capture, id)));
        }
        let submit = |(capture, id)| {
            let shared = shared.clone();
            tokio::spawn(async move { deliver_fixture(&shared, capture, &id).await })
        };
        let isolated = super::terminal::under_terminal_latch(&pool, work, submit).await;
        pool.close().await;
        db.drop().await;
        isolated.unwrap();
    }

    pub(super) async fn r3_poll(capture: &mut SupplyCapture, shared: &Arc<SharedData>) {
        capture.poll(shared).await;
    }

    #[tokio::test]
    async fn contested_old_receipt_does_not_block_new_primary_done_pg() {
        use crate::services::turn_orchestrator::native_settlement::{AttemptPhase, Disposition};
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let root = runtime.path().canonicalize().unwrap();
        let dir = root.join("runtime");
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let singleton =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let shared = r3_boot(&root, &singleton, &pool, 1);
        let channel = 9_054_720;
        let transcript = dir.join("contested.jsonl");
        let user = |id: &str, text: &str| json!({"type":"user", "uuid":id, "sessionId":"native", "message":{"content":text}});
        let old = [
            user("old", FRAME),
            user("old-stop", "[Request interrupted by user]"),
        ]
        .map(|row| format!("{row}\n"))
        .concat();
        std::fs::write(&transcript, &old).unwrap();
        let mut source = R3Source {
            target: json!({"host":"herdr_core","root":dir,"owner":"fixture-pane","execution_nonce":"incarnation-1"}),
            provider: "claude".into(),
            session_id: "native".into(),
            file: file_id(&transcript),
            transcript: transcript.clone(),
            offset: 0,
            binding_watermark: None,
        };
        bound_session_name(&shared, channel, &source.target).await;
        let mut attempts = Vec::new();
        for (message, text, offset, primary) in [
            (channel + 1, FRAME, 0, false),
            (channel + 2, FRAME, 0, false),
            (channel + 3, "new input", old.len() as u64, true),
        ] {
            source.offset = offset;
            let nonce = format!("attempt-{message}");
            let (id, key) = r3_reserve_at(
                &shared,
                channel,
                (message, text, r3_context(channel, message, text, &source)),
                &nonce,
                &source,
                primary,
                true,
            )
            .await;
            r3_owners(&shared)
                .bind_source(channel, &id, source.clone(), 1)
                .await
                .unwrap();
            r3_keyed(&shared, channel, &id, &key).await;
            attempts.push(id);
        }
        let owner = r3_channel(&shared, channel).await;
        let ticket = owner.lock().await.native_ticket(&attempts[2]).unwrap();
        let fixture = Fixture {
            history: Registry::at(dir.join("frames.json")),
            ticket,
            input: Value::Null,
        };
        b2b_active(&fixture, &shared).await;
        let mut capture = SupplyCapture::new(&fixture, &dir.join("contested-writer"), true);
        r3_poll(&mut capture, &shared).await;
        let rows = [
            user("new", "new input"),
            json!({"type":"assistant", "uuid":"answer", "sessionId":"native", "apiBlockIndex":0,
                "message":{"id":"answer", "role":"assistant", "stop_reason":"end_turn",
                    "content":[{"type":"text", "text":"new reply"}]}}),
            json!({"type":"system", "subtype":"turn_duration"}),
        ]
        .map(|row| format!("{row}\n"))
        .concat();
        std::fs::write(&transcript, format!("{old}{rows}")).unwrap();
        r3_poll(&mut capture, &shared).await;
        r3_poll(&mut capture, &shared).await;
        let state = owner.lock().await;
        let phases: Vec<_> = attempts
            .iter()
            .map(|id| state.settlement().attempt(id).unwrap().phase.clone())
            .collect();
        drop(state);
        pool.close().await;
        db.drop().await;
        assert!(
            matches!(
                phases[2],
                AttemptPhase::Retired {
                    disposition: Disposition::Executed,
                    ..
                }
            ),
            "{phases:?}"
        );
        assert!(
            phases[..2].iter().all(|phase| phase.unresolved()),
            "{phases:?}"
        );
    }

    #[tokio::test]
    async fn r3_not_sent_sibling_never_contests_the_absorbed_attempt_across_restart_pg() {
        use crate::services::claude_tui::owner_input;
        use crate::services::turn_orchestrator::native_settlement::{
            AttemptPhase, Disposition, Provenance, ReceiptKind,
            SourceBinding as NativeSourceBinding, SourceGrant, SourceId as NativeSourceId,
            SourceRelease,
        };
        use sha2::{Digest, Sha256};
        use std::io::Write;

        let runtime = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let root = runtime.path().canonicalize().unwrap();
        let dir = root.join("runtime");
        std::fs::create_dir_all(&dir).unwrap();
        let singleton =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let mut shared = r3_boot(&root, &singleton, &pool, 1);
        let (a, b) = (9_050_301, 9_050_311);
        let transcript = dir.join("r3-shared.jsonl");
        let prefix = [
            json!({"type":"user", "uuid":"predecessor", "sessionId":"native", "message":{"content":FRAME}}),
            json!({"type":"assistant", "uuid":"predecessor-answer", "sessionId":"native", "apiBlockIndex":0,
                "message":{"id":"predecessor-answer", "role":"assistant", "stop_reason":"end_turn",
                    "content":[{"type":"text", "text":"predecessor answer"}]}}),
            json!({"type":"system", "subtype":"turn_duration"}),
        ].iter().map(|row| format!("{row}\n")).collect::<String>();
        std::fs::write(&transcript, &prefix).unwrap();
        let end = prefix.len() as u64;
        let digest = hex::encode(Sha256::digest(prefix.as_bytes()));
        let file = file_id(&transcript);
        let first = R3Source {
            target: json!({"host":"herdr_core","root":"/r3","owner":"fixture-pane","execution_nonce":"incarnation-1"}),
            provider: "claude".into(),
            session_id: "native".into(),
            transcript: transcript.clone(),
            file,
            offset: 0,
            binding_watermark: None,
        };
        let mut overlap = first.clone();
        overlap.target = json!({"host":"herdr_core","root":"/r3","owner":"successor-pane","execution_nonce":"incarnation-2"});
        let successor = R3Source {
            offset: end,
            ..overlap.clone()
        };
        let physical = NativeSourceId {
            path: transcript.to_str().unwrap().into(),
            ino: file[1],
        };

        bound_session_name(&shared, a, &first.target).await;
        bound_session_name(&shared, b, &successor.target).await;
        let (left, left_key) = r3_reserve(&shared, a, "predecessor", &first, true, true).await;
        r3_owners(&shared)
            .bind_source(a, &left, first.clone(), 1)
            .await
            .unwrap();
        r3_keyed(&shared, a, &left, &left_key).await;
        let a_ticket = r3_channel(&shared, a)
            .await
            .lock()
            .await
            .native_ticket(&left)
            .unwrap();
        let fixture = Fixture {
            history: Registry::at(dir.join("frames.json")),
            ticket: a_ticket.clone(),
            input: Value::Null,
        };
        b2b_active(&fixture, &shared).await;
        let left_turn = crate::db::turns::discord_turn_id(a, a + 1);
        let b_turn = crate::db::turns::discord_turn_id(b, b + 1);
        let mut left_writer = SupplyCapture::new(&fixture, &dir.join("r3-left"), true);
        r3_poll(&mut left_writer, &shared).await;
        let completed: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM turns WHERE turn_id = $1 AND terminal_outcome = 'completed'",
        )
        .bind(&left_turn)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(completed, 1);
        {
            let owner = r3_channel(&shared, a).await;
            let store = owner.lock().await;
            assert!(matches!(
                store.settlement().attempt(&left).unwrap().phase,
                AttemptPhase::Retired { .. }
            ));
            assert_eq!(
                store
                    .settlement()
                    .provenance(&physical, ReceiptKind::User, 0),
                Provenance::Attempt(left.clone())
            );
            assert!(store.source_route(&physical).unwrap().seal.is_none());
        }

        let (not_sent, old_key) =
            r3_reserve(&shared, b, "not-sent-sibling", &overlap, false, true).await;
        let blocked = r3_owners(&shared)
            .bind_source(b, &not_sent, overlap.clone(), 1)
            .await
            .unwrap_err();
        assert_eq!(blocked.as_str(), "native source predecessor is still open");
        let mut target = overlap.target.clone();
        target["_attempt"] = serde_json::to_value(&old_key).unwrap();
        let (_, proof) = owner_input::capture_scope(
            "claude".into(),
            target,
            b,
            Arc::new(|_| Ok(())),
            Arc::new(|_, _| Ok(())),
            Arc::new(|_| Ok(())),
            || owner_input::vetoed(blocked.as_str()),
        );
        let proof = proof.unwrap();
        let old = r3_channel(&shared, b).await;
        old.lock()
            .await
            .confirm_no_first_key(&not_sent, &proof, false)
            .await
            .unwrap();
        shared
            .mailbox(ChannelId::new(b))
            .v2_request(move |slot| slot.as_mut().unwrap().hold_not_sent(&old_key, proof))
            .await
            .unwrap();
        assert!(old.lock().await.settlement().native_retry_pending());
        old.lock().await.ack_no_first_key(&not_sent).await.unwrap();
        assert!(!old.lock().await.settlement().native_retry_pending());
        assert!(matches!(
            old.lock()
                .await
                .settlement()
                .attempt(&not_sent)
                .unwrap()
                .phase,
            AttemptPhase::NotSent { .. }
        ));
        drop(old);

        stop_shared(shared).await;
        shared = r3_boot(&root, &singleton, &pool, 2);
        let (interrupted, _) =
            r3_reserve(&shared, b, "interrupted-handoff", &successor, false, false).await;
        assert_eq!(
            r3_owners(&shared)
                .bind_source(b, &interrupted, successor.clone(), 1)
                .await
                .unwrap_err(),
            blocked
        );
        r3_owners(&shared)
            .seal_execution_for_tests(a, "fixture-pane", "incarnation-1")
            .await
            .unwrap();
        let mut changed = prefix.as_bytes().to_owned();
        changed[0] = b' ';
        std::fs::write(&transcript, changed).unwrap();
        assert!(
            r3_owners(&shared)
                .bind_source(b, &interrupted, successor.clone(), 1)
                .await
                .is_err()
        );
        assert!(
            r3_channel(&shared, a)
                .await
                .lock()
                .await
                .source_route(&physical)
                .unwrap()
                .release
                .is_none()
        );
        std::fs::write(&transcript, &prefix).unwrap();
        {
            let before = r3_channel(&shared, a).await;
            let after = r3_channel(&shared, b).await;
            let mut before = before.lock().await;
            let mut after = after.lock().await;
            let route = before.source_route(&physical).unwrap();
            let release = SourceRelease {
                serial: route.serial,
                from: route.binding.clone(),
                to: NativeSourceBinding {
                    namespace: interrupted.namespace.clone(),
                    channel: b,
                    logical: "successor-pane".into(),
                    nonce: "incarnation-2".into(),
                    ordinal: 1,
                    session: successor.session_id.clone(),
                    file: successor.file,
                    start: end,
                },
                to_attempt: interrupted.clone(),
                through: end,
                digest: digest.clone(),
            };
            after
                .stage_source_grant(
                    &interrupted,
                    SourceGrant {
                        source: successor.clone(),
                        release: release.clone(),
                    },
                )
                .await
                .unwrap();
            before
                .release_source(physical.clone(), release)
                .await
                .unwrap();
            assert!(after.source_route(&physical).is_none());
            assert!(after.settlement().native_retry_pending());
        }
        stop_shared(shared).await;
        shared = r3_boot(&root, &singleton, &pool, 3);
        {
            let owner = r3_channel(&shared, b).await;
            let mailbox = shared.mailbox(ChannelId::new(b));
            let context = crate::services::discord::queue_dispatch::persistence_context(
                &shared,
                &ProviderKind::Claude,
                ChannelId::new(b),
            );
            mailbox
                .v2_ensure_channel(&context, ChannelId::new(b))
                .await
                .unwrap();
            r3_owners(&shared)
                .recover_source_grants(b, &owner)
                .await
                .unwrap();
            let mut store = owner.lock().await;
            assert_eq!(store.source_route(&physical).unwrap().floor, end);
            assert!(store.staged_source_grants().is_empty());
            store.recover_no_first_keys(&mailbox).await.unwrap();
            assert!(matches!(
                store.settlement().attempt(&interrupted).unwrap().phase,
                AttemptPhase::Abandoned { .. }
            ));
            assert!(!store.settlement().native_retry_pending());
        }
        let (right, right_key) =
            r3_reserve(&shared, b, "absorbed-attempt", &successor, false, false).await;
        r3_owners(&shared)
            .bind_source(b, &right, successor.clone(), 1)
            .await
            .unwrap();
        r3_keyed(&shared, b, &right, &right_key).await;

        stop_shared(shared).await;
        shared = r3_boot(&root, &singleton, &pool, 4);
        let right_owner = r3_channel(&shared, b).await;
        let ticket = right_owner.lock().await.native_ticket(&right).unwrap();
        let mut right_writer = SupplyCapture::resume_at_scope(
            &ticket,
            &dir.join("r3-right"),
            true,
            (0, hex::encode(Sha256::digest(b""))),
            file[0],
            ("successor-pane", "incarnation-2"),
            |event| vec![event],
        );
        r3_poll(&mut right_writer, &shared).await;
        {
            let store = right_owner.lock().await;
            let route = store.source_route(&physical).unwrap();
            let handoff = route.from.as_ref().unwrap();
            assert_eq!(
                (handoff.from.channel, handoff.to.channel, handoff.through),
                (a, b, end)
            );
            assert_eq!(handoff.digest, digest);
            assert_eq!((route.floor, route.serial), (end, 2));
            assert_eq!(
                store
                    .settlement()
                    .provenance(&physical, ReceiptKind::User, 0),
                Provenance::Unknown
            );
            assert!(matches!(
                store.settlement().attempt(&right).unwrap().phase,
                AttemptPhase::Keyed { .. }
            ));
        }

        let pasted =
            format!("<pasted_content id=\"abcd\">\n{FRAME}\n</pasted_content id=\"abcd\">");
        let queue = |operation| json!({"type":"queue-operation", "operation":operation, "sessionId":"native"});
        let mut enqueue = queue("enqueue");
        enqueue["content"] = json!(pasted);
        let mut absorbed = queue("remove");
        absorbed["content"] = json!(pasted);
        absorbed["reason"] = json!("absorbed_mid_turn");
        absorbed["commandUuid"] = json!("absorption-input");
        let rows = [
            queue("enqueue"),
            queue("dequeue"),
            json!({"type":"user", "uuid":"slot-turn", "sessionId":"native", "message":{"content":"slot turn"}}),
            enqueue,
            absorbed,
            json!({"type":"attachment", "uuid":"own-command", "sessionId":"native", "attachment":{
                "type":"queued_command", "prompt":pasted, "commandMode":"prompt", "origin":{"kind":"human"}}}),
            json!({"type":"assistant", "uuid":"own-answer", "sessionId":"native", "apiBlockIndex":0,
                "message":{"id":"own-answer", "role":"assistant", "stop_reason":"end_turn",
                    "content":[{"type":"text", "text":"the absorbed answer"}]}}),
            json!({"type":"system", "subtype":"turn_duration"}),
        ];
        let absorbed_start = end
            + rows[..4]
                .iter()
                .map(|row| format!("{row}\n").len() as u64)
                .sum::<u64>();
        let absorbed_row = end
            + rows[..5]
                .iter()
                .map(|row| format!("{row}\n").len() as u64)
                .sum::<u64>();
        let mut append = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        for row in rows {
            writeln!(append, "{row}").unwrap();
        }
        drop(append);
        r3_poll(&mut right_writer, &shared).await;
        r3_poll(&mut left_writer, &shared).await;
        let revision = {
            let store = right_owner.lock().await;
            let state = store.settlement();
            assert!(matches!(
                state.attempt(&not_sent).unwrap().phase,
                AttemptPhase::NotSent { .. }
            ));
            let result = state.attempt(&right).unwrap();
            assert!(matches!(
                result.phase,
                AttemptPhase::Retired {
                    disposition: Disposition::Executed,
                    ..
                }
            ));
            assert!(state.pending_effects().next().is_none());
            assert_eq!(
                state.provenance(&physical, ReceiptKind::User, 0),
                Provenance::Unknown
            );
            assert_eq!(
                state.provenance(&physical, ReceiptKind::Command, absorbed_row),
                Provenance::Attempt(right.clone())
            );
            state.revision()
        };
        r3_poll(&mut right_writer, &shared).await;
        assert_eq!(right_owner.lock().await.settlement().revision(), revision);
        let a_owner = r3_channel(&shared, a).await;
        {
            let store = a_owner.lock().await;
            let route = store.source_route(&physical).unwrap();
            assert_eq!(route.release.as_ref().unwrap().to.channel, b);
            assert!(!matches!(
                store
                    .settlement()
                    .provenance(&physical, ReceiptKind::Command, absorbed_row),
                Provenance::Attempt(_)
            ));
        }
        let queue = shared
            .mailbox(ChannelId::new(b))
            .v2_request(|slot| slot.as_ref().unwrap().json())
            .await
            .unwrap();
        assert!(queue["items"].as_array().unwrap().is_empty());
        assert!(queue["retained_inputs"].as_array().unwrap().is_empty());
        let committed = queue["terminal_identities"].as_array().unwrap();
        assert_eq!(committed.len(), 1);
        assert_eq!(committed[0]["identity"]["primary"], json!(b + 1));
        assert!(committed[0]["native_attempt"].is_null());
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM turns WHERE turn_id = ANY($1)")
            .bind(vec![left_turn, b_turn])
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            count, 1,
            "Observe must not create or repeat a primary receipt"
        );
        use crate::services::tui_o::{
            shadow::SourceRange,
            writer::{actor::native_input::NoticeOwner, input_notices::NoticeOrigin},
        };
        let origin = NoticeOrigin {
            logical_session: "successor-pane".into(),
            execution_nonce: "incarnation-2".into(),
            binding_seq: 1,
            record: SourceRange {
                source: SourceId {
                    path: transcript.clone(),
                    session_id: "native".into(),
                    dev: file[0],
                    ino: file[1],
                },
                start: absorbed_start,
                end: absorbed_row,
            },
        };
        let make_port = |shared: &Arc<SharedData>, channel| {
            crate::services::discord::turn_finalizer::active_supply::port(
                channel,
                shared.clone(),
                right_writer.bindings.clone(),
            )
        };
        {
            let locked = right_owner.lock().await;
            assert!(matches!(
                make_port(&shared, b)
                    .inner
                    .notice_owner(&origin, FRAME, "absorption-input", None),
                Ok(NoticeOwner::Busy),
            ));
            drop(locked);
        }
        drop(right_owner);
        drop(a_owner);
        crate::services::discord::turn_finalizer::active_supply::resume_at_boot(shared.clone(), b);
        stop_shared(shared).await;
        let shared = r3_boot(&root, &singleton, &pool, 5);
        assert!(matches!(
            make_port(&shared, b + 1000).inner.notice_owner(
                &origin,
                FRAME,
                "absorption-input",
                None
            ),
            Ok(NoticeOwner::Unowned),
        ));
        let native = make_port(&shared, b);
        assert!(matches!(
            native
                .inner
                .notice_owner(&origin, FRAME, "absorption-input", None),
            Ok(NoticeOwner::Pending),
        ));
        r3_channel(&shared, b).await;
        assert!(matches!(
            native
                .inner
                .notice_owner(&origin, FRAME, "absorption-input", None),
            Ok(NoticeOwner::Injected),
        ));
        let mut other = origin;
        other.record.start = absorbed_row;
        other.record.end = absorbed_row + 1;
        assert!(matches!(
            native
                .inner
                .notice_owner(&other, FRAME, "different-human", None),
            Ok(NoticeOwner::Unowned),
        ));
        pool.close().await;
        db.drop().await;
    }
}

mod renumber {
    use super::*;
    use crate::services::tui_o::writer::binding::{
        BindingCause, BindingEvent, BindingEvidence, BindingRecord, BindingTarget,
    };

    const STORED: u64 = 1 << 40;

    fn repin(channel: u64, old: &SourceId, new: &SourceId) -> BindingEvent {
        BindingEvent {
            seq: 2,
            channel_id: channel,
            provider: ShadowProvider::Claude,
            tmux_session: "fixture-pane".into(),
            execution_nonce: "incarnation-1".into(),
            committed_at: chrono::Utc::now(),
            record: BindingRecord::Bound {
                old: Some(old.clone()),
                new: BindingTarget::Source(new.clone()),
                cause: BindingCause::SameSessionVerified,
                parent_hint: None,
                evidence: BindingEvidence {
                    hook_event: "user_prompt_submit".into(),
                    received_at: chrono::Utc::now(),
                    reclaims: false,
                },
            },
        }
    }

    #[tokio::test]
    async fn hook_refresh_applies_a_renumber_and_settles_the_native_turn_pg() {
        verified_device_refresh(false).await;
    }

    #[tokio::test]
    async fn hook_refresh_settles_the_original_keyed_ticket_after_boot_pg() {
        verified_device_refresh(true).await;
    }

    async fn verified_device_refresh(restart: bool) {
        use super::native_redesign_red::r3_poll;
        use crate::services::turn_orchestrator::native_settlement::{
            AttemptPhase, Disposition as DurableDisposition,
        };
        use sha2::Digest;
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let root = runtime.path().canonicalize().unwrap();
        let dir = root.join("runtime");
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let singleton =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let mut shared = r3_boot(&root, &singleton, &pool, 1);
        let channel = 723_841 + u64::from(restart);
        let (f, attempt, key, _) = bound_fixture(&shared, &dir, channel).await;
        r3_keyed(&shared, channel, &attempt, &key).await;
        let source = f.ticket.source.as_ref().unwrap();
        let bytes = std::fs::read(&source.transcript).unwrap();
        let prefix = hex::encode(sha2::Sha256::digest(&bytes));
        let stored = source.file[0] ^ STORED;
        let id = |dev| SourceId {
            session_id: source.session_id.clone(),
            path: source.transcript.clone(),
            dev,
            ino: source.file[1],
        };
        let old = id(stored);
        let current = id(source.file[0]);
        let capture_dir = dir.join("native-device-refresh");
        let mut capture = SupplyCapture::resume_at_dev(
            &f,
            &capture_dir,
            true,
            (bytes.len() as u64, prefix.clone()),
            stored,
        );
        let old_cursor = capture.writer.store().cursor(&old).unwrap().clone();
        if restart {
            drop(capture);
            stop_shared(shared).await;
            shared = r3_boot(&root, &singleton, &pool, 2);
            capture = SupplyCapture::resume_at_dev(
                &f,
                &capture_dir,
                true,
                (bytes.len() as u64, prefix.clone()),
                stored,
            );
        }
        let owner = r3_channel(&shared, channel).await;
        assert!(
            owner
                .lock()
                .await
                .settlement()
                .attempt(&attempt)
                .unwrap()
                .phase
                .unresolved()
        );
        let event = repin(channel, &old, &current);
        capture.bindings.events.lock().unwrap().push(event);
        capture.bindings.notice.send_replace(2);
        let owed = capture.owed.len();
        r3_poll(&mut capture, &shared).await;
        let saved = owner
            .lock()
            .await
            .settlement()
            .attempt(&attempt)
            .unwrap()
            .phase
            .clone();
        assert!(matches!(
            &saved,
            AttemptPhase::Retired {
                disposition: DurableDisposition::Executed,
                ..
            }
        ));
        r3_poll(&mut capture, &shared).await;
        assert_eq!(
            owner
                .lock()
                .await
                .settlement()
                .attempt(&attempt)
                .unwrap()
                .phase,
            saved
        );
        assert_eq!(
            capture.writer.store().binding_checkpoint().unwrap(),
            Some(2)
        );
        assert_eq!(capture.owed.len(), owed);
        let cursor = capture.writer.store().cursor(&current).unwrap();
        assert_eq!(
            (cursor.captured_through, &cursor.prefix_hash),
            (old_cursor.captured_through, &old_cursor.prefix_hash)
        );
        assert!(capture.writer.store().cursor(&old).is_none());
        pool.close().await;
        db.drop().await;
    }
}
