use crate::services::discord::turn_finalizer::terminal_handler::native_supply::native_completion::{hook_tests::RECORD_REGISTRY_LOCK, record};
use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::inflight;
use crate::services::discord::{receipt_settle, turn_finalizer::native_prepare::BootInputs};
use crate::services::tui_input::human_frame::history::v2::native::{Outcome, Settlement};
use crate::services::tui_o::writer::input_facts::native::Evidence;
use serde_json::json;
use sqlx::PgPool;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const NS: &str = "native-fixture";

struct CompletionFixture {
    _runtime: TestRuntimeRootGuard,
    db: TestPostgresDb,
    pool: PgPool,
    root: PathBuf,
}

impl CompletionFixture {
    async fn new() -> Self {
        let runtime = TestRuntimeRootGuard::new();
        Self::in_runtime(runtime).await
    }

    async fn in_runtime(runtime: TestRuntimeRootGuard) -> Self {
        let root = runtime.path().join("runtime");
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        Self {
            _runtime: runtime,
            db,
            pool,
            root,
        }
    }

    fn input(&self, channel: u64) -> Fixture {
        Fixture::at(self.root.join("injected_frames.json"), channel, true)
    }

    fn shared(&self, generation: u64) -> Arc<SharedData> {
        let mut shared = b2b_shared(Some(self.pool.clone()));
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = generation;
        shared
    }

    async fn restore(&self, shared: &Arc<SharedData>) {
        BootInputs::prepare(&self.root, 2)
            .unwrap()
            .restore(shared)
            .await
            .unwrap();
    }

    async fn close(self) {
        self.pool.close().await;
        self.db.drop().await;
    }
}

fn on_disk(channel: u64) -> Option<inflight::InflightTurnState> {
    inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel)
}

fn cleanup_complete(f: &Fixture) -> bool {
    f.history
        .try_native_settlement(NS, &f.ticket)
        .unwrap()
        .cleanup_complete
}

async fn during_registry_lock<T>(path: &Path, action: impl Future<Output = T>) -> T {
    let held = Arc::new(AtomicBool::new(false));
    let result = RECORD_REGISTRY_LOCK
        .scope((path.to_path_buf(), held.clone()), action)
        .await;
    assert!(
        held.load(Ordering::SeqCst),
        "registry lock fixture ran at the record boundary"
    );
    result
}

fn proof(f: &Fixture, body: Option<&str>, disposition: Disposition) -> Evidence {
    let assistant = |id: &str, text: &str| {
        format!(
            "{}\n",
            json!({"type":"assistant","uuid":id,"sessionId":"native",
            "message":{"id":id,"role":"assistant","content":[{"type":"text","text":text}]}})
        )
    };
    let opening = format!(
        "{}\n",
        json!({"type":"user","uuid":"own","sessionId":"native",
        "message":{"content":"한국어 원본 입력"}})
    );
    let opening_end = opening.len() as u64;
    let earlier = body.map_or(String::new(), |_| assistant("earlier", "earlier answer"));
    let start = opening_end + earlier.len() as u64;
    let mut text = opening + &earlier;
    if let Some(body) = body {
        text += &assistant("answer", body);
        text += &format!(
            "{}\n",
            json!({"type":"user","uuid":"follower","sessionId":"native",
            "message":{"content":"follower prompt"}})
        );
        text += &assistant("continuation", "continued answer");
    }
    let closer_start = text.len() as u64;
    text += &format!(
        "{}\n",
        json!({"type":"system","subtype":"turn_duration","sessionId":"native"})
    );
    let end = text.len() as u64;
    std::fs::write(&f.ticket.source.as_ref().unwrap().transcript, text).unwrap();
    Evidence::completed_for_test(
        NS.into(),
        f.ticket.clone(),
        start,
        (opening_end, closer_start, end),
        "own".into(),
        disposition,
    )
}

fn durable(f: &Fixture, evidence: &Evidence) -> Settlement {
    f.history.note_native_any_key(NS, &f.ticket).unwrap();
    let outcome = Outcome {
        disposition: evidence.disposition.clone(),
        range: Some([evidence.range.0, evidence.range.1]),
        extra: serde_json::Map::from_iter([("native_proof".into(), json!(evidence))]),
    };
    assert!(
        f.history
            .record_native_outcome(NS, &f.ticket, &outcome)
            .unwrap()
    );
    f.history.try_native_settlement(NS, &f.ticket).unwrap()
}

fn turn(row: &inflight::InflightTurnState) -> String {
    format!("discord:{}:{}", row.channel_id, row.user_msg_id)
}

async fn transcript(pool: &PgPool, turn_id: &str) -> Option<(String, bool)> {
    sqlx::query_as(
        "SELECT assistant_message, channel_context FROM session_transcripts WHERE turn_id = $1",
    )
    .bind(turn_id)
    .fetch_optional(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn clear_while_native_settlement_is_pending_completes_the_original_reaction_pg() {
    clear_and_finish_original_reaction(false).await;
}

#[tokio::test]
async fn clear_after_o_post_preserves_the_original_reaction_without_a_native_outcome_pg() {
    clear_and_finish_original_reaction(true).await;
}

async fn clear_and_finish_original_reaction(already_posted: bool) {
    use crate::services::discord::turn_finalizer::native_prepare::Handle;
    use crate::services::discord::{
        admin_host_guard::tests::Recorder, commands, turn_view_reconciler as tv,
    };
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use poise::serenity_prelude::MessageId;

    use crate::services::discord::outbound::o_delivery_evidence::tests::Fixture as Posted;
    use crate::services::tui_input::human_frame::history::v2::{
        Registry,
        native::{Episode, Ticket},
    };
    use crate::services::tui_o::store::{delivery_evidence, ledger::PieceOutcome};

    let fixture = CompletionFixture::new().await;
    let channel = 1_430_000_000_000_018_691 + u64::from(already_posted);
    let mut posted = None;
    let f = if already_posted {
        let answer = Posted::typed_with_prefix(channel, &["posted answer"], 0).await;
        let plan = answer.plan();
        assert!(plan.completed);
        assert_eq!(answer.port.messages.lock().unwrap().len(), 1);
        let piece = &plan.pieces[0];
        let snapshot = delivery_evidence::local(
            &answer.root,
            channel,
            &[(piece.key.clone(), piece.index)],
            Instant::now() + WAIT_CAP,
        )
        .unwrap();
        assert!(matches!(
            snapshot
                .latest_piece(&piece.key, piece.index)
                .unwrap()
                .1
                .outcome,
            Some(PieceOutcome::Posted(_))
        ));

        let history = Registry::at(fixture.root.join("injected_frames.json"));
        let message = answer.row.user_msg_id;
        let key = json!({"identity":{"primary":message,"sources":[{"message_id":message,"queued_generation":1}]},
            "attempt":{"nonce":"clear-attempt","provider":"claude",
                "target":{"host":"herdr","owner":"fixture-pane","execution_nonce":"incarnation-1"},
                "source":{"kind":"existing","session_id":answer.source.session_id,"transcript":answer.source.path,
                    "file":[answer.source.dev,answer.source.ino],"offset":0}}});
        let input = json!({"identity":key["identity"],"attempt":key["attempt"],
            "original":{"author_id":7},"payload":{"frame":"input"}});
        history.prepare(NS, &input).unwrap();
        let ticket = Ticket {
            source: Some(history.source(NS, &key).unwrap()),
            key,
            channel_id: channel,
            owning_episode: Some(Episode {
                user_message_id: message,
                turn_nonce: "clear-episode".into(),
                generation: 1,
                extra: Default::default(),
            }),
            extra: Default::default(),
        };
        history.prepare_native(NS, &ticket).unwrap();
        posted = Some(answer);
        Fixture {
            history,
            ticket,
            input,
        }
    } else {
        Fixture::at(fixture.root.join("clear.json"), channel, true)
    };
    let shared = fixture.shared(1);
    let (key, actor) = b2b_active(&f, &shared).await;
    let row = b2b_row(&f);
    shared
        .turn_finalizer
        .register_start(key, ProviderKind::Claude, RelayOwnerKind::None, &shared);
    let custody = await_within(
        Handle::prepare(
            &shared,
            key,
            Some(actor.clone()),
            f.history.clone(),
            NS.into(),
            f.ticket.clone(),
        ),
        WAIT_CAP,
    )
    .await
    .unwrap();
    let api = Recorder::start().await;
    let rest = crate::services::discord::shared_state::test_rest::install(api.http.clone());
    let message = MessageId::new(key.user_msg_id);
    let target = tv::TurnViewTarget::intake_user_message(key.channel_id, message);
    assert!(
        tv::note_intake_turn_started_current(
            &shared,
            &api.http,
            key.channel_id,
            message,
            "queued_replay_input_started",
        )
        .await
    );
    let ops = || {
        shared
            .turn_view_reconciler
            .ops()
            .into_iter()
            .filter(|op| op.target == target)
            .map(|op| (op.emoji, op.add))
            .collect::<Vec<_>>()
    };
    assert_eq!(ops(), [('⏳', true)]);
    let pending = if already_posted {
        f.history.note_native_any_key(NS, &f.ticket).unwrap();
        f.history.try_native_settlement(NS, &f.ticket).unwrap()
    } else {
        durable(&f, &proof(&f, Some("posted answer"), Disposition::Executed))
    };
    assert_eq!(pending.outcome.is_none(), already_posted);
    assert!(!pending.cleanup_complete);
    if let Some(posted) = posted.as_ref() {
        use std::io::Write;
        assert!(
            f.history
                .native_classification_for_channel(channel)
                .unwrap()
                .registrations
                .iter()
                .any(|registration| registration.namespace == NS
                    && registration.ticket == f.ticket
                    && registration.receipts.is_empty())
        );
        let mut transcript = std::fs::OpenOptions::new()
            .append(true)
            .open(&posted.source.path)
            .unwrap();
        transcript.write_all(br#"{"type":"system""#).unwrap();
    }

    await_within(
        commands::clear_channel_session_state(
            &api.http,
            &shared,
            &ProviderKind::Claude,
            key.channel_id,
            "!clear",
        ),
        WAIT_CAP,
    )
    .await
    .unwrap();
    let mailbox = shared.mailbox(key.channel_id);
    assert!(mailbox.cancel_token().await.unwrap().is_none());
    let rerun = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        "obsolete-remint".into(),
    )));
    assert_eq!(
        mailbox
            .recovery_kickoff(
                rerun,
                poise::serenity_prelude::UserId::new(7),
                Some(message)
            )
            .await,
        crate::services::turn_orchestrator::RecoveryKickoffResult::Unavailable,
    );
    let next_actor = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        "clear-successor".into(),
    )));
    let next_message = MessageId::new(key.user_msg_id + 1);
    mailbox
        .restore_active_turn(
            next_actor.clone(),
            poise::serenity_prelude::UserId::new(7),
            next_message,
        )
        .await;
    let successor = Fixture::at_execution(
        fixture.root.join("clear-successor.json"),
        key.channel_id.get() + 1,
        true,
        "successor-execution",
    );
    let source = successor.ticket.source.as_ref().unwrap();
    let mut successor_row = inflight::InflightTurnState::new(
        ProviderKind::Claude,
        key.channel_id.get(),
        None,
        7,
        next_message.get(),
        next_message.get(),
        "next".into(),
        Some(source.session_id.clone()),
        Some("fixture-pane".into()),
        source.transcript.to_str().map(str::to_owned),
        None,
        0,
    );
    successor_row.turn_nonce = next_actor.turn_nonce().map(str::to_owned);
    successor_row.born_generation = key.generation;
    successor_row.hosted_execution_nonce = Some("successor-execution".into());
    inflight::save_inflight_state_create_new(&successor_row).unwrap();
    assert!(
        tv::note_intake_turn_started_current(
            &shared,
            &api.http,
            key.channel_id,
            next_message,
            "successor_input_started",
        )
        .await
    );

    if let Some(posted) = posted.as_ref() {
        let saved = f.history.try_native_settlement(NS, &f.ticket).unwrap();
        let bytes = std::fs::read(&posted.source.path).unwrap();
        assert_eq!(
            saved.extra["control_intent"]["clear"]["through"],
            json!(bytes.len())
        );
        let original = &bytes[..posted.row.last_offset as usize];
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&posted.source.path)
            .unwrap();
        file.write_all(b",\"subtype\":\"metadata\"}\n").unwrap();
        file.write_all(original).unwrap();
    }

    await_within(
        async {
            loop {
                if f.history
                    .try_native_settlement(NS, &f.ticket)
                    .is_ok_and(|saved| saved.cleanup_complete)
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        },
        WAIT_CAP,
    )
    .await;
    let outcome = f
        .history
        .try_native_settlement(NS, &f.ticket)
        .unwrap()
        .outcome
        .unwrap();
    assert_eq!(outcome.disposition, Disposition::Executed);
    if let Some(posted) = posted.as_ref() {
        assert_eq!(outcome.range.unwrap()[1], posted.row.last_offset);
        assert_eq!(outcome.extra["native_proof"]["membership_row"], "input");
        assert_eq!(posted.port.messages.lock().unwrap().len(), 1);
    } else {
        assert_eq!(Some(outcome), pending.outcome);
    }
    assert_eq!(ops(), [('⏳', true), ('⏳', false), ('✅', true)]);
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT terminal_outcome FROM turns WHERE turn_id = $1")
            .bind(turn(&row))
            .fetch_one(&fixture.pool)
            .await
            .unwrap(),
        "completed",
    );
    assert!(Arc::ptr_eq(
        &mailbox.cancel_token().await.unwrap().unwrap(),
        &next_actor
    ));
    let next = on_disk(key.channel_id.get()).unwrap();
    assert_eq!(next.user_msg_id, next_message.get());
    assert_eq!(next.turn_nonce, successor_row.turn_nonce);
    assert_eq!(
        next.hosted_execution_nonce,
        successor_row.hosted_execution_nonce
    );
    let next = tv::TurnViewTarget::intake_user_message(key.channel_id, next_message);
    assert_eq!(
        shared
            .turn_view_reconciler
            .ops()
            .into_iter()
            .filter(|op| op.target == next)
            .map(|op| (op.emoji, op.add))
            .collect::<Vec<_>>(),
        [('⏳', true)]
    );
    assert!(
        tv::note_intake_turn_completed(
            &shared,
            &api.http,
            key.channel_id,
            message,
            key.generation,
            "late_native_completion",
        )
        .await
    );
    assert_eq!(ops(), [('⏳', true), ('⏳', false), ('✅', true)]);
    drop(custody);
    drop(rest);
    fixture.close().await;
}

#[tokio::test]
async fn posted_body_without_a_closer_at_clear_cannot_authorize_cancellation() {
    use crate::services::discord::{admin_host_guard::tests::Recorder, commands};
    use crate::services::tui_o::{
        store::ledger::PieceOutcome,
        writer::{deliver::Step, pieces::Derived},
    };
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use std::io::Write;

    let fixture = CompletionFixture::new().await;
    let f = fixture.input(1_430_000_000_000_018_694);
    let path = &f.ticket.source.as_ref().unwrap().transcript;
    let records = [
        json!({"type":"user","uuid":"own","sessionId":"native","message":{"content":"한국어 원본 입력"}}),
        json!({"type":"assistant","uuid":"partial","sessionId":"native","apiBlockIndex":0,
            "message":{"id":"partial","role":"assistant","content":[{"type":"text","text":"partly streamed answer"}]}}),
    ];
    std::fs::write(
        path,
        records
            .iter()
            .map(|row| format!("{row}\n"))
            .collect::<String>(),
    )
    .unwrap();
    let mut output = SupplyCapture::new(&f, &fixture.root, true);
    let (derived, piece) = output
        .owed
        .iter()
        .find_map(|derived| match derived {
            Derived::Piece(piece) if piece.payload.contains("partly streamed answer") => {
                Some((derived.clone(), piece.clone()))
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(output.writer.deliver(&derived).await, Step::Done);
    assert!(matches!(
        output
            .writer
            .store()
            .ledger()
            .latest_piece(&piece.unit_key, piece.index)
            .unwrap()
            .1
            .outcome,
        Some(PieceOutcome::Posted(_))
    ));
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(br#"{"type":"system","subtype":"turn_duration""#)
        .unwrap();
    let row = b2b_row(&f);
    let shared = fixture.shared(1);
    let (key, actor) = b2b_active(&f, &shared).await;
    supply_register(&f, &shared, key, Some(actor)).await;
    let posted = f.history.try_native_settlement(NS, &f.ticket).unwrap();
    assert!(posted.outcome.is_none() && !posted.extra.contains_key("control_intent"));
    let api = Recorder::start().await;
    let rest = crate::services::discord::shared_state::test_rest::install(api.http.clone());
    await_within(
        commands::clear_channel_session_state(
            &api.http,
            &shared,
            &ProviderKind::Claude,
            key.channel_id,
            "!clear",
        ),
        WAIT_CAP,
    )
    .await
    .unwrap();
    await_within(
        async {
            while !cleanup_complete(&f) {
                tokio::task::yield_now().await;
            }
        },
        WAIT_CAP,
    )
    .await;
    let saved = f.history.try_native_settlement(NS, &f.ticket).unwrap();
    let outcome = saved.outcome.unwrap();
    assert_eq!(outcome.disposition, Disposition::Cancelled);
    assert!(outcome.extra.contains_key("control_proof"));
    assert!(on_disk(row.channel_id).is_none());
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT terminal_outcome FROM turns WHERE turn_id = $1")
            .bind(turn(&row))
            .fetch_one(&fixture.pool)
            .await
            .unwrap(),
        "cancelled"
    );
    drop(rest);
    fixture.close().await;
}

#[test]
fn clear_refuses_a_missing_or_unbounded_native_source() {
    let runtime = TestRuntimeRootGuard::new();
    let root = runtime.path().join("runtime");
    let f = Fixture::at(
        root.join("bad-clear-source.json"),
        1_430_000_000_000_018_695,
        true,
    );
    let row = b2b_row(&f);
    f.history.note_native_any_key(NS, &f.ticket).unwrap();
    let path = &f.ticket.source.as_ref().unwrap().transcript;
    let held = path.with_extension("held");
    let admit = || f.history.try_native_clear(NS, &f.ticket, Some(json!(&row)));
    let no_intent = || {
        let saved = f.history.try_native_settlement(NS, &f.ticket).unwrap();
        assert!(saved.outcome.is_none() && !saved.extra.contains_key("control_intent"));
    };
    std::fs::rename(path, &held).unwrap();
    assert!(admit().is_err());
    no_intent();
    std::fs::rename(held, path).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(64 * 1024 * 1024 + 1)
        .unwrap();
    assert!(admit().is_err());
    no_intent();
}

#[tokio::test]
async fn boot_offer_refuses_a_native_closer_past_retained_clear_pg() {
    use crate::services::discord::turn_finalizer::{
        native_prepare::validate_saved_record, terminal_handler::native_supply,
    };
    use crate::services::tui_o::{shadow::SourceRange, writer::input_notices::NoticeOrigin};
    use crate::test_support::wait::{WAIT_CAP, await_within};

    let fixture = CompletionFixture::new().await;
    let channel = 1_430_000_000_000_018_696;
    let f = fixture.input(channel);
    let row = b2b_row(&f);
    let path = &f.ticket.source.as_ref().unwrap().transcript;
    let prefix = format!(
        "{}\n",
        json!({"type":"user","uuid":"own","sessionId":"native","message":{"content":"한국어 원본 입력"}})
    );
    std::fs::write(path, &prefix).unwrap();
    f.history.note_native_any_key(NS, &f.ticket).unwrap();
    let intent = f
        .history
        .try_native_clear(NS, &f.ticket, Some(json!(&row)))
        .unwrap();
    let through = intent.clear.unwrap().through;
    assert_eq!(through, prefix.len() as u64);
    std::fs::write(path, b"").unwrap();
    let booted = fixture.shared(2);
    fixture.restore(&booted).await;
    assert!(
        !booted
            .turn_finalizer
            .native_boot_ready(ChannelId::new(channel))
            .await
    );
    let mut batch = b2b_batch(&f);
    batch.generation = 2;
    batch.binding_seq = 1;
    let evidence = &batch.evidence[0];
    assert_eq!(evidence.range.0, through);
    assert!(evidence.range.1 > through);
    let forged = Outcome {
        disposition: Disposition::Executed,
        range: Some([evidence.range.0, evidence.range.1]),
        extra: serde_json::Map::from_iter([("native_proof".into(), json!(evidence))]),
    };
    let origin = NoticeOrigin {
        record: SourceRange {
            source: batch.binding.source.clone(),
            start: 0,
            end: batch.through,
        },
        logical_session: "fixture-pane".into(),
        binding_seq: 1,
        execution_nonce: "incarnation-1".into(),
    };
    let capture = SupplyCapture::new(&f, &fixture.root.join("late-boot-store"), true);
    let port = native_supply::port(channel, booted.clone(), capture.bindings);
    let records = || native_supply::BOOT_RECORDS.with(std::cell::Cell::get);
    let before = records();
    let refusal = "native result exceeds retained clear execution boundary";
    assert_eq!(
        await_within(port.inner.offer(batch.clone(), batch, 0, origin), WAIT_CAP).await,
        Err(refusal.into())
    );
    assert_eq!(records(), before + 1);
    let mut saved = f.history.native_boot_record(NS, &f.ticket).unwrap();
    assert!(saved.settlement.outcome.is_none() && !saved.settlement.cleanup_complete);
    saved.settlement.outcome = Some(forged);
    assert_eq!(validate_saved_record(&saved), Err(refusal.into()));
    fixture.close().await;
}

#[tokio::test]
async fn nonclear_executed_boot_acks_with_or_without_a_runtime_row_pg() {
    use crate::services::discord::{admin_host_guard::tests::Recorder, turn_view_reconciler as tv};
    use poise::serenity_prelude::MessageId;

    for (channel, witnessed) in [
        (1_430_000_000_000_018_697, true),
        (1_430_000_000_000_018_698, false),
    ] {
        let fixture = CompletionFixture::new().await;
        let f = fixture.input(channel);
        let row = witnessed.then(|| b2b_row(&f));
        let before = durable(&f, &proof(&f, None, Disposition::Executed));
        f.history
            .try_native_control(NS, &f.ticket, Disposition::Cancelled, None)
            .unwrap();
        let intent = f
            .history
            .try_native_settlement(NS, &f.ticket)
            .unwrap()
            .extra["control_intent"]
            .clone();
        assert!(intent.is_object() && intent["row"].is_null() && intent["clear"].is_null());
        let api = Recorder::start().await;
        let rest = crate::services::discord::shared_state::test_rest::install(api.http.clone());
        let id = ChannelId::new(channel);
        if let Some(row) = row.as_ref() {
            assert!(
                tv::note_intake_turn_started_current(
                    &fixture.shared(1),
                    &api.http,
                    id,
                    MessageId::new(row.user_msg_id),
                    "native_before_boot"
                )
                .await
            );
        }
        let booted = fixture.shared(2);
        fixture.restore(&booted).await;
        assert!(booted.turn_finalizer.native_boot_ready(id).await);
        let after = f.history.try_native_settlement(NS, &f.ticket).unwrap();
        assert!(after.cleanup_complete);
        assert_eq!(after.outcome, before.outcome);
        assert!(on_disk(channel).is_none());
        if let Some(row) = row.as_ref() {
            let target =
                tv::TurnViewTarget::intake_user_message(id, MessageId::new(row.user_msg_id));
            assert_eq!(
                booted
                    .turn_view_reconciler
                    .ops()
                    .into_iter()
                    .filter(|op| op.target == target)
                    .map(|op| (op.emoji, op.add))
                    .collect::<Vec<_>>(),
                [('⏳', false), ('✅', true)]
            );
        }
        drop(rest);
        fixture.close().await;
    }
}

#[tokio::test]
async fn nonclear_executed_live_without_row_acks_cleanup_pg() {
    use crate::test_support::wait::{WAIT_CAP, await_within};

    let fixture = CompletionFixture::new().await;
    let f = fixture.input(1_430_000_000_000_018_699);
    let shared = fixture.shared(1);
    let (key, actor) = b2b_active(&f, &shared).await;
    supply_register(&f, &shared, key, Some(actor.clone())).await;
    let before = durable(&f, &proof(&f, None, Disposition::Executed));
    f.history
        .try_native_control(NS, &f.ticket, Disposition::Cancelled, None)
        .unwrap();
    assert!(on_disk(key.channel_id.get()).is_none());
    await_within(
        async {
            while !shared
                .turn_finalizer
                .native_settled(key, &actor)
                .await
                .unwrap()
            {
                tokio::task::yield_now().await;
            }
        },
        WAIT_CAP,
    )
    .await;
    let after = f.history.try_native_settlement(NS, &f.ticket).unwrap();
    assert!(after.cleanup_complete);
    assert_eq!(after.outcome, before.outcome);
    assert!(
        shared
            .mailbox(key.channel_id)
            .cancel_token()
            .await
            .unwrap()
            .is_none()
    );
    fixture.close().await;
}

#[tokio::test]
async fn boot_recovers_a_retained_clear_before_native_outcome_pg() {
    use crate::services::discord::{admin_host_guard::tests::Recorder, turn_view_reconciler as tv};
    use poise::serenity_prelude::MessageId;

    let fixture = CompletionFixture::new().await;
    let f = fixture.input(1_430_000_000_000_018_693);
    let row = b2b_row(&f);
    f.history.note_native_any_key(NS, &f.ticket).unwrap();
    b2b_batch(&f);
    let api = Recorder::start().await;
    let rest = crate::services::discord::shared_state::test_rest::install(api.http.clone());
    let channel = ChannelId::new(row.channel_id);
    let message = MessageId::new(row.user_msg_id);
    let old = fixture.shared(1);
    assert!(
        tv::note_intake_turn_started_current(
            &old,
            &api.http,
            channel,
            message,
            "queued_replay_input_started",
        )
        .await
    );
    assert_eq!(old.turn_view_reconciler.ops().last().unwrap().emoji, '⏳');

    f.history
        .try_native_clear(NS, &f.ticket, Some(serde_json::to_value(&row).unwrap()))
        .unwrap();
    let saved = f.history.try_native_settlement(NS, &f.ticket).unwrap();
    assert!(saved.outcome.is_none());
    assert_eq!(
        inflight::GuardedClearOutcome::for_native_snapshot_with_detail(
            &ProviderKind::Claude,
            &row,
            false
        )
        .0,
        inflight::GuardedClearOutcome::Cleared,
    );

    let booted = fixture.shared(2);
    fixture.restore(&booted).await;
    assert!(cleanup_complete(&f));
    assert_eq!(
        f.history
            .try_native_settlement(NS, &f.ticket)
            .unwrap()
            .outcome
            .unwrap()
            .disposition,
        Disposition::Executed,
    );
    let target = tv::TurnViewTarget::intake_user_message(channel, message);
    assert_eq!(
        booted
            .turn_view_reconciler
            .ops()
            .into_iter()
            .filter(|operation| operation.target == target)
            .map(|operation| (operation.emoji, operation.add))
            .collect::<Vec<_>>(),
        [('⏳', false), ('✅', true)],
    );
    drop(rest);
    fixture.close().await;
}

#[tokio::test]
async fn native_8148_completion_records_only_its_own_run_once_pg() {
    use crate::db::session_transcripts::{
        RecentContextBoundary, RecentContextBoundaryKind, fetch_recent_channel_prompt_context,
        record_recent_context_boundary,
    };

    let fixture = CompletionFixture::new().await;
    let pool = &fixture.pool;
    let shared = fixture.shared(1);
    let boundary = RecentContextBoundary {
        kind: RecentContextBoundaryKind::Cleared,
        previous_session: None,
    };
    for (index, (case, context)) in [
        ("shared", Some(true)),
        ("routine", Some(false)),
        ("covered", Some(true)),
        ("clear-fence", Some(false)),
        ("cancelled", None),
        ("replaced", None),
        ("cleared", None),
        ("unreadable", None),
    ]
    .into_iter()
    .enumerate()
    {
        let channel = ChannelId::new(81480500 + index as u64);
        let f = Fixture::at(
            fixture.root.join(format!("{case}.json")),
            channel.get(),
            true,
        );
        let mut row = b2b_row(&f);
        if case == "routine" {
            row.routine_presentation = row.routine_presentation.clone().isolate_run();
        }
        let key = TurnKey::new(channel, row.user_msg_id, row.born_generation)
            .with_episode_nonce(row.turn_nonce.as_deref());
        let channel = channel.to_string();
        let clear = || record_recent_context_boundary(Some(pool), &channel, &boundary);
        let turn_id = turn(&row);
        inflight::save_inflight_state(&row).unwrap();
        let disposition = if case == "cancelled" {
            Disposition::Cancelled
        } else {
            Disposition::Executed
        };
        let evidence = proof(&f, Some("own answer"), disposition);
        let settlement = durable(&f, &evidence);
        if case == "routine" {
            sqlx::query("INSERT INTO routines (id, script_ref, name) VALUES ('native-completion', 'fixture', 'fixture')").execute(pool).await.unwrap();
            sqlx::query("INSERT INTO routine_runs (id, routine_id, turn_id, result_json) VALUES ('run', 'native-completion', $1, $2)")
                .bind(&turn_id).bind(json!({"channel_id":channel})).execute(pool).await.unwrap();
        }
        match case {
            "replaced" => {
                let mut successor = row.clone();
                successor.turn_start_offset = Some(1);
                inflight::save_inflight_state(&successor).unwrap();
            }
            "cleared" => assert!(inflight::clear_inflight_state(
                &ProviderKind::Claude,
                row.channel_id
            )),
            "clear-fence" => clear().await.unwrap(),
            "unreadable" => {
                std::fs::write(&f.ticket.source.as_ref().unwrap().transcript, "").unwrap()
            }
            _ => {}
        }
        let replay = || record(&shared, &settlement, &evidence, key, Some(&row), None);
        let rows = || {
            sqlx::query_as::<_, (i64, String, bool)>(
                "SELECT id, assistant_message, channel_context FROM session_transcripts WHERE turn_id = $1",
            )
            .bind(&turn_id)
            .fetch_all(pool)
        };
        replay().await;
        let saved = rows().await.unwrap();
        assert_eq!(saved.len(), usize::from(context.is_some()), "{case}");
        if let Some(expected) = context {
            let (_, body, channel_context) = &saved[0];
            assert!(
                body.contains("own answer") && body.contains("continued answer"),
                "{case}: {body}"
            );
            assert!(!body.contains("earlier answer"), "{case}: {body}");
            assert_eq!(*channel_context, expected, "{case}");
        }
        let clears: &[bool] = match case {
            "covered" => &[true, false],
            "clear-fence" => &[false, true],
            _ => &[false],
        };
        for &clear_before_replay in clears {
            if clear_before_replay {
                clear().await.unwrap();
            }
            replay().await;
            assert_eq!(rows().await.unwrap(), saved, "{case}");
            if matches!(case, "covered" | "clear-fence") {
                let (pairs, pending) = fetch_recent_channel_prompt_context(pool, &channel, 3)
                    .await
                    .unwrap();
                assert_eq!(pending.unwrap().kind, boundary.kind, "{case}");
                assert_eq!(pairs.len(), usize::from(case == "covered"), "{case}");
                if let Some(pair) = pairs.first() {
                    assert_eq!(pair.user_message, row.user_text);
                    assert_eq!(pair.assistant_message, saved[0].1);
                }
            }
        }
    }
    fixture.close().await;
}

#[tokio::test]
async fn native_claude_tool_offsets_persist_pg() {
    use crate::services::discord::session_runtime::remember_thread_parent_for_tests;
    use crate::services::tui_o::writer::input_facts::native::Projection;
    use sha2::{Digest, Sha256};

    let fixture = CompletionFixture::new().await;
    let shared = fixture.shared(1);
    let started_at = "2026-12-05T03:00:00.100Z";
    let prompt = |id, body, timestamp: Option<&str>| {
        json!({"type":"user","uuid":id,"sessionId":"native","timestamp":timestamp,
            "message":{"role":"user","content":body}})
    };
    let assistant = |id, block, timestamp: Option<&str>| {
        json!({"type":"assistant","uuid":id,"sessionId":"native","apiBlockIndex":0,
            "timestamp":timestamp,"message":{"id":id,"role":"assistant","content":[block]}})
    };
    let tool = |id, span_id: Option<&str>, timestamp| {
        assistant(
            id,
            json!({"type":"tool_use","id":span_id,"name":"Bash","input":{"command":"pwd"}}),
            timestamp,
        )
    };
    let close = json!({"type":"system","subtype":"turn_duration","sessionId":"native"});
    let cases = [
        (855601, "herdr", None, Some(started_at)),
        (855602, "tmux", Some(855600), Some(started_at)),
        (855603, "herdr", None, None),
    ];
    for (channel, host, parent, opener_time) in cases {
        let f = Fixture::at_target(
            fixture.root.join(format!("{channel}.json")),
            channel,
            true,
            json!({"host":host,"owner":"fixture-pane","root":"/tmp","execution_nonce":"incarnation-1"}),
        );
        let mut row = b2b_row(&f);
        if let Some(parent) = parent {
            let thread = ChannelId::new(channel);
            remember_thread_parent_for_tests(thread, ChannelId::new(parent));
            row.channel_name = Some(
                crate::services::discord::session_runtime::synthetic_thread_channel_name(
                    "fixture", thread,
                ),
            );
            inflight::save_inflight_state(&row).unwrap();
        }
        let source = f.ticket.source.as_ref().unwrap();
        let records = [
            prompt("before", "earlier prompt", Some("2026-12-05T02:59:00Z")),
            tool("earlier", Some("toolu_earlier"), Some(started_at)),
            close.clone(),
            prompt("own", "한국어 원본 입력", opener_time),
            tool("first", Some("toolu_first"), Some(started_at)),
            tool(
                "second",
                Some("toolu_second"),
                Some("2026-12-05T03:00:01.456Z"),
            ),
            tool("untimed", Some("toolu_untimed"), None),
            tool(
                "reversed",
                Some("toolu_reversed"),
                Some("2026-12-05T03:00:00.099999Z"),
            ),
            tool("unidentified", None, Some("2026-12-05T03:00:02.100Z")),
            assistant("answer", json!({"type":"text","text":"own answer"}), None),
            close.clone(),
            prompt("after", "later prompt", None),
            tool("later", Some("toolu_later"), None),
            close.clone(),
        ];
        let transcript: String = records.iter().map(|record| format!("{record}\n")).collect();
        std::fs::write(&source.transcript, &transcript).unwrap();

        let binding = SourceBinding {
            channel_id: channel,
            provider: ShadowProvider::Claude,
            source: SourceId {
                session_id: source.session_id.clone(),
                path: source.transcript.clone(),
                dev: source.file[0],
                ino: source.file[1],
            },
        };
        let hash = hex::encode(Sha256::digest(transcript.as_bytes()));
        let (_, projection) = Projection::reopen(binding, transcript.len() as u64, &hash).unwrap();
        let registrations = f.history.native_evidence_registrations_for_test().unwrap();
        let analysis = projection.unwrap().analyze(&registrations).unwrap();
        let [evidence] = analysis.evidence.as_slice() else {
            panic!("expected one verified run for {host} in {channel}: {analysis:?}");
        };
        let key = TurnKey::new(
            ChannelId::new(channel),
            row.user_msg_id,
            row.born_generation,
        )
        .with_episode_nonce(row.turn_nonce.as_deref());
        let settlement = durable(&f, evidence);
        record(&shared, &settlement, evidence, key, Some(&row), None).await;

        let events: serde_json::Value =
            sqlx::query_scalar("SELECT events_json FROM session_transcripts WHERE turn_id = $1")
                .bind(turn(&row))
                .fetch_one(&fixture.pool)
                .await
                .unwrap();
        let tools = events
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["kind"] == "tool_use");
        let actual: Vec<_> = tools
            .map(|event| {
                (
                    event.get("span_id").cloned(),
                    event.get("offset_ms").cloned(),
                )
            })
            .collect();
        let expected = [
            (Some("toolu_first"), Some(0)),
            (Some("toolu_second"), Some(1356)),
            (Some("toolu_untimed"), None),
            (Some("toolu_reversed"), None),
            (None, Some(2000)),
        ]
        .map(|(id, offset)| {
            (
                id.map(|id| json!(id)),
                opener_time.and(offset).map(|ms| json!(ms)),
            )
        });
        assert_eq!(actual, expected, "{host} in {channel}: {events}");
    }
    fixture.close().await;
}

#[tokio::test]
async fn native_completion_keeps_the_input_checkmark_across_reconciliation_pg() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::discord::turn_view_reconciler::{
        TurnViewTarget, note_intake_turn_cleared, note_intake_turn_completed,
        sweep_orphan_tui_anchor_reactions,
    };
    use crate::services::tui_o::cutover::test_override::force_channels;
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use poise::serenity_prelude::MessageId;
    use std::collections::BTreeSet;

    let fixture = CompletionFixture::new().await;
    let f = fixture.input(1_430_000_000_000_008_487);
    let shared = fixture.shared(2);
    let mut row = b2b_row(&f);
    row.runtime_kind = Some(ClaudeTui);
    inflight::save_inflight_state(&row).unwrap();
    let _owned = force_channels(&[(row.channel_id, ClaudeTui)]);
    let target = TurnViewTarget::intake_user_message(
        ChannelId::new(row.channel_id),
        MessageId::new(row.user_msg_id),
    );
    let view = fixture.root.join(format!(
        "discord_turn_view_reconciler/intake_user_message/{}-{}.json",
        row.channel_id, row.user_msg_id
    ));
    // This saved queue view represents both waiting reactions on the original message.
    crate::services::discord::runtime_store::atomic_write(
        &view,
        &json!({
            "version": 2, "provider": "claude", "kind": "intake_user_message",
            "channel_id": row.channel_id, "message_id": row.user_msg_id,
            "owner_generation": row.born_generation, "owner_turn_id": turn(&row),
            "applied": "queued", "identity_label": "intake", "token_hash": shared.token_hash,
        })
        .to_string(),
    )
    .unwrap();
    durable(
        &f,
        &proof(&f, Some("restored answer"), Disposition::Executed),
    );

    await_within(fixture.restore(&shared), WAIT_CAP).await;

    let cleared = on_disk(row.channel_id).is_none() && cleanup_complete(&f);
    let http = Arc::new(poise::serenity_prelude::Http::new("test-token"));
    for _ in 0..3 {
        await_within(
            sweep_orphan_tui_anchor_reactions(&shared, &ProviderKind::Claude),
            WAIT_CAP,
        )
        .await;
        // A late watcher commit can carry the captured turn after the native row is gone.
        assert!(
            await_within(
                note_intake_turn_completed(
                    &shared,
                    &http,
                    target.channel_id,
                    target.message_id,
                    row.born_generation,
                    "tmux_watcher_terminal_commit",
                ),
                WAIT_CAP,
            )
            .await
        );
    }
    assert!(
        await_within(
            note_intake_turn_cleared(
                &shared,
                &http,
                target.channel_id,
                target.message_id,
                row.born_generation,
                "clear",
            ),
            WAIT_CAP,
        )
        .await
    );

    let mut visible = BTreeSet::from(['⏳', '📬']);
    let mut checkmark_ops = Vec::new();
    for op in shared
        .turn_view_reconciler
        .ops()
        .into_iter()
        .filter(|op| op.target == target)
    {
        if op.emoji == '✅' {
            checkmark_ops.push(op.add);
        }
        if op.add {
            visible.insert(op.emoji);
        } else {
            visible.remove(&op.emoji);
        }
    }
    fixture.close().await;
    assert!(
        cleared,
        "the restored turn completed and released its inflight row"
    );
    assert_eq!(
        checkmark_ops,
        [true],
        "the completed input's checkmark flickered"
    );
    assert_eq!(
        visible,
        BTreeSet::from(['✅']),
        "the first input still has stale reactions"
    );
}

#[tokio::test]
async fn native_8148_completion_empty_boot_ignores_watcher_mirror_and_retries_once_pg() {
    let fixture = CompletionFixture::new().await;
    let f = fixture.input(81480520);
    let shared = fixture.shared(2);
    let pool = &fixture.pool;
    let mut row = b2b_row(&f);
    let turn_id = turn(&row);
    row.terminal_delivery_committed = true;
    row.full_response = "wrong watcher outcome".into();
    row.user_text = "DISPATCH: unrelated native boot quote".into();
    inflight::save_inflight_state(&row).unwrap();
    let evidence = proof(&f, None, Disposition::Executed);
    f.history.note_native_any_key(NS, &f.ticket).unwrap();

    fixture.restore(&shared).await;
    let (kept, _) = receipt_settle::settle_boot(&shared, vec![row.clone()]).await;
    assert!(
        kept.is_empty(),
        "native row reached legacy restore dispatch inference"
    );
    assert!(on_disk(row.channel_id).is_some());
    let mut row = on_disk(row.channel_id).unwrap();
    row.input_origin_ids = vec!["native-receipt-origin".into()];
    inflight::save_inflight_state(&row).unwrap();
    let unavailable = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://fixture@127.0.0.1:1/unavailable")
        .unwrap();
    unavailable.close().await;
    assert!(
        !receipt_settle::record_or_stamp(
            Some(&unavailable),
            &row,
            crate::db::turns::TerminalOutcome::Completed,
        )
        .await
    );
    let row = on_disk(row.channel_id).unwrap();
    assert!(row.terminal_receipt.is_some());
    let shared = fixture.shared(2);
    fixture.restore(&shared).await;
    let admitted =
        receipt_settle::settle_marked_row(&shared, &ProviderKind::Claude, row.channel_id).await;
    let (kept, _) = receipt_settle::settle_boot(&shared, vec![row.clone()]).await;
    assert!(
        kept.is_empty() && !admitted && on_disk(row.channel_id).is_some(),
        "watcher receipt retry deleted the native row"
    );
    let origins: Vec<String> =
        sqlx::query_scalar("SELECT consumed_origin_ids FROM turns WHERE turn_id = $1")
            .bind(&turn_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(origins, row.input_origin_ids);

    durable(&f, &evidence);
    fixture.restore(&shared).await;
    fixture.restore(&shared).await;
    assert_eq!(transcript(pool, &turn_id).await, None);
    assert!(cleanup_complete(&f));
    fixture.close().await;
}

#[tokio::test]
async fn native_8148_fix1_boot_dynamic_channel_transcript_pg() {
    use crate::logging::pg_census::test_access::{acquire_census, census_pool};

    let fixture = CompletionFixture::new().await;
    let measured = census_pool(&fixture.db.database_url, 4).await;
    let mut shared = b2b_shared(Some(measured.clone()));
    Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = 2;
    let (dispatch, acquires) = acquire_census();
    let pool = &fixture.pool;
    for (index, (case, primary, channel_offset, records)) in [
        ("primary", "primary", 0, true),
        ("alias", "new-primary", 0, true),
        ("foreign", "foreign", 500, false),
        ("unregistered-key", "different-primary", 0, false),
    ]
    .into_iter()
    .enumerate()
    {
        let f = fixture.input(81480530 + index as u64);
        let mut row = b2b_row(&f);
        let channel = ChannelId::new(row.channel_id);
        assert!(
            !shared.core.lock().await.sessions.contains_key(&channel),
            "{case}"
        );
        assert!(
            crate::services::discord::adk_session::registered_channel_fallback_name(
                channel,
                &ProviderKind::Claude,
            )
            .is_none(),
            "{case}"
        );
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id)
             VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3) RETURNING id",
        )
        .bind(format!("fixture-host:{primary}")).bind(&shared.token_hash)
        .bind((row.channel_id + channel_offset).to_string()).fetch_one(pool).await.unwrap();
        let key = format!("fixture-host:{case}");
        if case == "alias" {
            sqlx::query(
                "INSERT INTO session_key_aliases (session_key, session_id) VALUES ($1, $2)",
            )
            .bind(&key)
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
        }
        row.session_key = Some(key);
        let turn_id = turn(&row);
        inflight::save_inflight_state(&row).unwrap();
        durable(
            &f,
            &proof(&f, Some("restored answer"), Disposition::Executed),
        );
        if case == "alias" {
            let _capture = tracing::dispatcher::set_default(&dispatch);
            during_registry_lock(
                &fixture.root.join("injected_frames.json"),
                fixture.restore(&shared),
            )
            .await;
        } else {
            fixture.restore(&shared).await;
        }
        assert!(on_disk(row.channel_id).is_none());
        let stored = transcript(pool, &turn_id).await;
        if records {
            assert!(
                stored.is_some_and(|(body, context)| body.contains("restored answer") && context),
                "dynamic channel loses its transcript at boot: {case}"
            );
        } else {
            assert_eq!(stored, None, "{case}");
        }
    }
    measured.close().await;
    fixture.close().await;
    let paths = [
        "native_completion.scope",
        "native_completion.transcript",
        "native_completion.selector",
        "native_completion.receipt",
    ];
    assert_eq!(
        paths.map(|path| acquires(path) > 0),
        [true; 4],
        "native completion census attribution {paths:?}, unscoped={}",
        acquires("unscoped")
    );
}

#[test]
fn native_completion_logs_delayed_actor_ack_with_stage_timings() {
    use crate::logging::tests::capture_logs_with_default_filter;
    use crate::services::discord::turn_finalizer::{
        actor_state::FinalizeMsg, test_support::manual_inbox,
    };
    use crate::test_support::wait::{WAIT_CAP, await_within};

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let logs = capture_logs_with_default_filter(|| {
        runtime.block_on(async {
            let root = TestRuntimeRootGuard::new();
            let f = Fixture::at(
                root.path().join("runtime/injected_frames.json"),
                81480536,
                true,
            );
            let shared = b2b_shared(None);
            let (key, actor) = b2b_active(&f, &shared).await;
            b2b_row(&f);
            let prepared = NativePrepared::capture(
                &f.history,
                NS,
                f.ticket.clone(),
                key,
                Some(actor),
                &shared,
            )
            .await
            .unwrap();
            prepared.any_key(&f.history).unwrap();
            let batch = b2b_batch(&f);
            let target = &f.ticket.source.as_ref().unwrap().target;
            let work = prepared
                .admit(&batch, &batch, 0, target, &f.history, &shared)
                .await
                .unwrap();
            let (finalizer, mut inbox) = manual_inbox();
            let actor = shared.turn_finalizer.tx.clone();
            tokio::time::pause();
            let (result, ()) = tokio::join!(
                await_within(
                    finalizer.submit_native(work, f.history.clone(), shared),
                    WAIT_CAP
                ),
                async {
                    let Some(msg @ FinalizeMsg::Native { .. }) =
                        await_within(inbox.recv(), WAIT_CAP).await
                    else {
                        panic!("expected native cleanup request");
                    };
                    tokio::time::advance(Duration::from_secs(5)).await;
                    assert!(actor.send(msg).is_ok());
                },
            );
            assert!(result.unwrap());
            assert!(cleanup_complete(&f) && on_disk(key.channel_id.get()).is_none());
        });
    });
    let event = logs
        .lines()
        .find(|line| line.contains("[native] turn completion delayed"))
        .unwrap_or_else(|| panic!("missing delayed native completion event: {logs}"));
    for (field, expected) in [("prepare_ms", 0), ("records_ms", 0), ("cleanup_ms", 5_000)] {
        let field = format!("{field}={expected}");
        assert!(
            event.split_whitespace().any(|part| part == field),
            "{event}"
        );
    }
}

#[tokio::test]
async fn native_8148_fix1_live_record_survives_registry_contention_pg() {
    let fixture = CompletionFixture::new().await;
    let f = fixture.input(81480535);
    let shared = fixture.shared(1);
    let (key, actor) = b2b_active(&f, &shared).await;
    let row = b2b_row(&f);
    inflight::save_inflight_state(&row).unwrap();
    let prepared =
        NativePrepared::capture(&f.history, NS, f.ticket.clone(), key, Some(actor), &shared)
            .await
            .unwrap();
    let batch = b2b_batch(&f);
    prepared.any_key(&f.history).unwrap();
    let target = &f.ticket.source.as_ref().unwrap().target;
    let work = prepared
        .admit(&batch, &batch, 0, target, &f.history, &shared)
        .await
        .unwrap();
    assert!(
        during_registry_lock(
            &fixture.root.join("injected_frames.json"),
            b2b_submit(&shared, work, &f.history)
        )
        .await
        .unwrap()
    );
    assert!(cleanup_complete(&f) && on_disk(row.channel_id).is_none());
    fixture.close().await;
}

/// A native turn leaves its run's session as the channel selector the next turn and a restart
/// resume; a user clear, a pane that moved on and another channel's row are left as they are.
#[test]
fn native_8261_completion_stores_the_run_session_as_channel_selector_pg() {
    use crate::db::session_transcripts::{
        clear_fence_pg_tests::CLEARED, record_recent_context_boundary,
    };
    use crate::services::tui_prompt_dedupe as dedupe;
    let _rotations = dedupe::lock_claude_session_rotations_for_tests();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let fixture = CompletionFixture::new().await;
        let (pool, shared) = (&fixture.pool, fixture.shared(1));
        let cases = ["after-clear", "fresh", "boot", "cleared", "clear-boundary", "rotated", "foreign"];
        for (index, case) in cases.into_iter().enumerate() {
            let channel_id = 82610500 + index as u64;
            let after_clear = case == "after-clear";
            let message_id = if after_clear {
                record_recent_context_boundary(Some(pool), &channel_id.to_string(), &CLEARED).await.unwrap();
                let millis = chrono::Utc::now().timestamp_millis() + 1 - 1_420_070_400_000;
                (millis as u64) << 22
            } else {
                channel_id + 1
            };
            let f = Fixture::at_message(
                fixture.root.join(format!("{case}.json")),
                channel_id,
                message_id,
                true,
                json!({"host":"herdr","owner":"fixture-pane","execution_nonce":"incarnation-1"}),
            );
            let mut row = b2b_row(&f);
            let (channel, key) = (ChannelId::new(row.channel_id), format!("fixture-host:{case}"));
            let run = f.ticket.source.as_ref().unwrap().session_id.clone();
            let owner = row.channel_id + if case == "foreign" { 500 } else { 0 };
            sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id) VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3)")
                .bind(&key).bind(&shared.token_hash).bind(owner.to_string()).execute(pool).await.unwrap();
            row.session_key = Some(key.clone());
            row.tmux_session_name = Some(format!("pane-{case}"));
            inflight::save_inflight_state(&row).unwrap();
            if case != "boot" {
                crate::services::discord::host_defer_gate::tests::map_channel(&shared, channel, case).await;
                shared.core.lock().await.sessions.get_mut(&channel).unwrap().cleared = case == "cleared";
            }
            if case == "clear-boundary" {
                record_recent_context_boundary(Some(pool), &row.channel_id.to_string(), &CLEARED).await.unwrap();
            }
            if case == "rotated" {
                dedupe::record_claude_session_rotation(dedupe::ClaudeSessionRotation {
                    tmux_session_name: "pane-rotated".into(),
                    old_session_id: Some(run.clone()),
                    old_output_path: String::new(),
                    old_last_offset: 0,
                    new_session_id: "moved-on".into(),
                    new_output_path: String::new(),
                    observed_drain_frontier: 0,
                    polls_without_drain_progress: 0,
                    selector_followed: false,
                    left_session_ids: Vec::new(),
                });
            }
            if after_clear {
                use crate::services::discord::turn_finalizer::terminal_handler::native_supply::{
                    native_completion::hook_tests::HOLD_SETTLEMENT_LOCK, port,
                };
                use crate::services::tui_o::{shadow::SourceRange, writer::input_notices::NoticeOrigin};
                use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};

                let (key, actor) = b2b_active(&f, &shared).await;
                supply_register(&f, &shared, key, Some(actor)).await;
                let mut batch = b2b_batch(&f);
                batch.generation = key.generation;
                batch.binding_seq = 1;
                let origin = NoticeOrigin {
                    record: SourceRange { source: batch.binding.source.clone(), start: 0, end: batch.through },
                    logical_session: "fixture-pane".into(),
                    binding_seq: batch.binding_seq,
                    execution_nonce: "incarnation-1".into(),
                };
                let capture = SupplyCapture::new(&f, &fixture.root.join("after-clear-store"), true);
                let port = port(channel_id, shared.clone(), capture.bindings);
                let lock_path = fixture.root.join("after-clear.lock");
                let open_lock = || {
                    std::fs::OpenOptions::new().read(true).write(true).open(&lock_path).unwrap()
                };
                let lock = open_lock();
                let first = HOLD_SETTLEMENT_LOCK
                    .scope(lock.try_clone().unwrap(), await_within(
                        port.inner.offer(batch.clone(), batch, 0, origin), WAIT_CAP,
                    ))
                    .await;
                lock.unlock().unwrap();
                assert_eq!(first, Err("native control history busy".into()));
                let revision = f.history.native_classification_revision().unwrap();
                HOLD_SETTLEMENT_LOCK
                    .scope(lock.try_clone().unwrap(), await_within(port.inner.retry(), WAIT_CAP))
                    .await;
                assert!(matches!(open_lock().try_lock(), Err(std::fs::TryLockError::WouldBlock)));
                lock.unlock().unwrap();
                assert_eq!(f.history.native_classification_revision().unwrap(), revision);
                assert!(!cleanup_complete(&f));
                assert!(on_disk(channel_id).is_some());
                poll_within(async || {
                    port.inner.retry().await;
                    cleanup_complete(&f).then_some(()).ok_or_else(|| "AFTER_CLEAR cleanup pending".into())
                }, Duration::from_secs(3), "retry AFTER_CLEAR at the same revision").await.unwrap();
                let saved = f.history.native_settlement(NS, &f.ticket).unwrap();
                assert!(saved.cleanup_complete);
                assert_eq!(saved.outcome.unwrap().disposition, Disposition::Executed);
            } else {
                let evidence = proof(&f, Some("own answer"), Disposition::Executed);
                let settlement = durable(&f, &evidence);
                let turn = TurnKey::new(channel, row.user_msg_id, row.born_generation)
                    .with_episode_nonce(row.turn_nonce.as_deref());
                record(&shared, &settlement, &evidence, turn, Some(&row), None).await;
            }
            let expected = match case {
                "after-clear" | "fresh" | "boot" => Some(run),
                "rotated" => Some("moved-on".to_string()),
                _ => None,
            };
            let stored: (Option<String>, Option<String>) = sqlx::query_as("SELECT claude_session_id, raw_provider_session_id FROM sessions WHERE session_key = $1")
                .bind(&key).fetch_one(pool).await.unwrap();
            assert_eq!(stored, (expected.clone(), expected.clone()), "{case}");
            let cached = shared.core.lock().await.sessions.get(&channel).and_then(|live| live.session_id.clone());
            assert_eq!(cached, expected.filter(|_| case != "boot"), "{case}");
        }
        fixture.close().await;
    });
}
