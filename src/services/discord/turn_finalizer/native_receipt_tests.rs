use super::native_redesign_red::{r3_boot, r3_keyed, stop_shared};
use super::terminal::{EffectOwner, effect_fixture, effect_fixture_with_context};
use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::turn_finalizer::active_supply::port;
use crate::services::discord::turn_stop::codex_stop_delivery_test_support::Switch;
use crate::services::discord::turn_stop::{CommandStop, begin_user_stop};
use crate::services::tui_o::writer::actor::Owing;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, AttemptPhase, Disposition as ResultKind, EffectStep,
};
use serde_json::{Value, json};
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::time::Duration;
use tokio::sync::oneshot;

const FRAME: &str = "한국어 원본 입력";
const CLOSE: &str = r#"{"type":"system","subtype":"turn_duration"}"#;

fn answer(id: &str, text: &str) -> Value {
    json!({
        "type":"assistant", "uuid":id, "sessionId":"native", "apiBlockIndex":0,
        "message":{"id":id, "role":"assistant", "stop_reason":"end_turn",
                   "content":[{"type":"text", "text":text}]}
    })
}

fn user(id: &str, text: &str) -> Value {
    json!({"type":"user", "uuid":id, "sessionId":"native", "message":{"content":text}})
}

fn refusal(target: &str) -> Value {
    json!({"type":"system", "subtype":"model_refusal_no_fallback", "uuid":format!("{target}-stop"),
        "sessionId":"native", "isSidechain":false, "content":"", "refusedUserMessageUuid":target})
}

fn command(text: &str) -> Value {
    json!({"type":"attachment", "uuid":"own-command", "sessionId":"native", "attachment":{
        "type":"queued_command", "prompt":text, "commandMode":"prompt", "origin":{"kind":"human"}
    }})
}

fn slot_rows(transcript: &mut File) {
    for row in [
        json!({"type":"queue-operation", "operation":"enqueue", "sessionId":"native"}),
        json!({"type":"queue-operation", "operation":"dequeue", "sessionId":"native"}),
        user("slot-turn", "slot turn"),
    ] {
        writeln!(transcript, "{row}").unwrap();
    }
}

fn absorption_before_close(transcript: &mut File, text: &str) {
    for row in [
        json!({"type":"queue-operation", "operation":"enqueue", "sessionId":"native", "content":text}),
        json!({"type":"queue-operation", "operation":"remove", "sessionId":"native", "content":text,
            "reason":"absorbed_mid_turn"}),
        command(text),
        answer("own-answer", "the absorbed answer"),
    ] {
        writeln!(transcript, "{row}").unwrap();
    }
}

fn absorption_rows(transcript: &mut File, text: &str) {
    absorption_before_close(transcript, text);
    writeln!(transcript, "{CLOSE}").unwrap();
}

fn pasted_frame() -> String {
    format!("<pasted_content id=\"abcd\">\n{FRAME}\n</pasted_content id=\"abcd\">")
}

async fn native_poll(capture: &mut SupplyCapture, shared: &Arc<SharedData>) {
    let port = port(
        capture.writer.channel(),
        shared.clone(),
        capture.bindings.clone(),
    );
    capture.sources.follow(&mut capture.writer).unwrap();
    capture
        .sources
        .capture(&mut capture.writer, &mut capture.deriver, &mut capture.owed)
        .unwrap();
    capture.sources.tend(&mut capture.writer).unwrap();
    capture.sources.offer_native(&port).await;
}

async fn live(shared: &Arc<SharedData>, channel: u64) -> Value {
    use crate::services::discord::turn_finalizer::live_turn::read;
    json!(read(shared, channel, None).await.unwrap())
}

#[tokio::test]
async fn a_running_turn_never_shows_the_next_turn_pg() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    let channel = 940_000_000_010_164;
    let (f, _, _owner) = registered_primary(&shared, &root, channel, "dlg:10164:own").await;
    b2b_active(&f, &shared).await;
    let mut transcript = primary_rows(&f, false);
    let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
    native_poll(&mut capture, &shared).await;
    let own = live(&shared, channel).await;
    assert_eq!(own[0]["assistant_message"], "the native answer");
    let (next, reply) = (user("next", "next"), answer("reply", "next answer"));
    writeln!(transcript, "{CLOSE}\n{next}\n{reply}").unwrap();
    assert_eq!(live(&shared, channel).await, own);
    native_poll(&mut capture, &shared).await;
    assert_eq!(live(&shared, channel).await, json!([]));
    pool.close().await;
    db.drop().await;
}

async fn active_owner(shared: &SharedData, channel: u64) -> EffectOwner {
    shared
        .restart
        .native_channel_owners
        .get()
        .unwrap()
        .existing(channel)
        .await
        .unwrap()
        .unwrap()
}

async fn reactions_drained(owner: &EffectOwner) {
    poll_within(
        async || {
            let owed = owner.lock().await.pending_reactions();
            owed.is_empty()
                .then_some(())
                .ok_or_else(|| format!("owed reactions: {owed:?}"))
        },
        WAIT_CAP,
        "the finished turn drains its own reactions",
    )
    .await
    .unwrap();
}

async fn retired(owner: &EffectOwner, id: &AttemptId, expected: ResultKind) {
    let store = owner.lock().await;
    assert!(matches!(
        store.settlement().attempt(id).unwrap().phase,
        AttemptPhase::Retired { disposition, .. } if disposition == expected
    ));
    assert_eq!(
        store
            .settlement()
            .pending_effects()
            .filter(|(key, _)| *key == id)
            .count(),
        0
    );
}

async fn owned_receipts(owner: &EffectOwner, id: &AttemptId) -> Vec<String> {
    owner
        .lock()
        .await
        .native_evidence_registrations()
        .iter()
        .find(|registration| {
            registration.namespace == id.namespace
                && registration.ticket.key.nonce() == Some(id.key.as_str())
        })
        .unwrap()
        .receipts
        .clone()
}

#[tokio::test]
async fn a_restored_queued_command_remains_pending_until_its_turn_ends_pg() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let live = r3_boot(&root, &authority, &pool, 1);
    let (f, id, owner) = effect_fixture(
        &live,
        &root.join("runtime/command.json"),
        8289004,
        false,
        receipt_target(&live, &root, 8289004).await,
    )
    .await;
    let text = pasted_frame();
    let mut transcript = File::options()
        .append(true)
        .open(&f.ticket.source.as_ref().unwrap().transcript)
        .unwrap();
    for row in [
        json!({"type":"user", "uuid":"refused-note", "sessionId":"native",
            "origin":{"kind":"task-notification"},
            "message":{"content":"<task-notification>done</task-notification>"}}),
        refusal("refused-note"),
        json!({"type":"attachment", "uuid":"note", "attachment":{
            "type":"queued_command", "prompt":text, "commandMode":"task-notification",
            "origin":{"kind":"task-notification"}
        }}),
        answer("note-answer", "task done"),
        serde_json::from_str(CLOSE).unwrap(),
        json!({"type":"queue-operation", "operation":"enqueue", "content":text}),
        json!({"type":"queue-operation", "operation":"remove", "content":text}),
    ] {
        writeln!(transcript, "{row}").unwrap();
    }
    drop(owner);
    drop(live);
    let shared = r3_boot(&root, &authority, &pool, 2);
    let owner = active_owner(&shared, f.ticket.channel_id).await;
    let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
    {
        let store = owner.lock().await;
        assert_eq!(store.settlement().epoch(), 2);
        assert!(matches!(
            store.settlement().attempt(&id).unwrap().phase,
            AttemptPhase::Keyed { .. }
        ));
    }

    native_poll(&mut capture, &shared).await;
    assert!(matches!(
        owner.lock().await.settlement().attempt(&id).unwrap().phase,
        AttemptPhase::Keyed { .. }
    ));
    assert!(owned_receipts(&owner, &id).await.is_empty());

    writeln!(
        transcript,
        "{}\n{}",
        command(&text),
        answer("own-answer", "the queued answer")
    )
    .unwrap();
    native_poll(&mut capture, &shared).await;
    assert_eq!(owned_receipts(&owner, &id).await, ["own-command"]);
    assert!(matches!(
        owner.lock().await.settlement().attempt(&id).unwrap().phase,
        AttemptPhase::Receipted { .. }
    ));

    writeln!(transcript, "{CLOSE}").unwrap();
    native_poll(&mut capture, &shared).await;
    retired(&owner, &id, ResultKind::Executed).await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_busy_paste_absorbed_after_a_contentless_enqueue_is_delivered_across_restart_pg() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let live = r3_boot(&root, &authority, &pool, 1);
    let (f, id, owner) = effect_fixture(
        &live,
        &root.join("runtime/absorb.json"),
        8487004,
        false,
        receipt_target(&live, &root, 8487004).await,
    )
    .await;
    let mut transcript = File::options()
        .append(true)
        .open(&f.ticket.source.as_ref().unwrap().transcript)
        .unwrap();
    slot_rows(&mut transcript);
    drop(owner);
    drop(live);
    let shared = r3_boot(&root, &authority, &pool, 2);
    let owner = active_owner(&shared, f.ticket.channel_id).await;
    let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
    native_poll(&mut capture, &shared).await;
    assert!(owned_receipts(&owner, &id).await.is_empty());
    absorption_rows(&mut transcript, &pasted_frame());
    native_poll(&mut capture, &shared).await;
    retired(&owner, &id, ResultKind::Executed).await;
    assert_eq!(owned_receipts(&owner, &id).await, ["own-command"]);
    drop(owner);
    stop_shared(shared).await;

    let reboot = r3_boot(&root, &authority, &pool, 3);
    let owner = active_owner(&reboot, f.ticket.channel_id).await;
    let revision = owner.lock().await.settlement().revision();
    let mut replay = SupplyCapture::new(&f, &root.join("writer-reopened"), true);
    native_poll(&mut replay, &reboot).await;
    retired(&owner, &id, ResultKind::Executed).await;
    assert_eq!(owned_receipts(&owner, &id).await, ["own-command"]);
    assert_eq!(owner.lock().await.settlement().revision(), revision);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn ownerless_tui_turn_confirms_only_executed_discord_joins_pg() {
    use std::collections::BTreeSet;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    shared
        .turn_view_reconciler
        .record_test_reactions(Arc::new(poise::serenity_prelude::Http::new("")));

    for (channel, expected, settled) in [
        (
            940_000_000_008_310,
            ResultKind::Executed,
            (BTreeSet::from(['✅']), 1),
        ),
        (
            940_000_000_008_320,
            ResultKind::Cancelled,
            (BTreeSet::from(['🛑']), 0),
        ),
    ] {
        let message = channel + 1;
        let observed = || {
            let mut reactions = BTreeSet::new();
            let mut confirmations = 0;
            for op in shared.turn_view_reconciler.ops().into_iter().filter(|op| {
                op.target.channel_id.get() == channel && op.target.message_id.get() == message
            }) {
                if op.add {
                    confirmations += usize::from(op.emoji == '✅');
                    reactions.insert(op.emoji);
                } else {
                    reactions.remove(&op.emoji);
                }
            }
            (reactions, confirmations)
        };
        let joined = (BTreeSet::from(['➕']), 0);
        let (f, id, owner) = effect_fixture(
            &shared,
            &root.join(format!("runtime/ownerless-{channel}.json")),
            channel,
            false,
            receipt_target(&shared, &root, channel).await,
        )
        .await;
        let mut transcript = File::options()
            .append(true)
            .open(&f.ticket.source.as_ref().unwrap().transcript)
            .unwrap();
        slot_rows(&mut transcript);
        absorption_before_close(&mut transcript, &pasted_frame());
        let mut capture = SupplyCapture::new(&f, &root.join(format!("writer-{channel}")), true);
        native_poll(&mut capture, &shared).await;
        assert_eq!(observed(), joined);

        if expected == ResultKind::Executed {
            writeln!(transcript, "{CLOSE}").unwrap();
        } else {
            let interrupt = user("interrupt", "[Request interrupted by user]");
            writeln!(transcript, "{interrupt}").unwrap();
        }
        native_poll(&mut capture, &shared).await;
        retired(&owner, &id, expected).await;
        poll_within(
            async || {
                let reactions = observed();
                (reactions == settled)
                    .then_some(())
                    .ok_or_else(|| format!("ownerless join reactions: {reactions:?}"))
            },
            WAIT_CAP,
            "terminal effect drains reactions for ownerless Discord join",
        )
        .await
        .unwrap();
        assert_eq!(observed(), settled);
    }

    pool.close().await;
    db.drop().await;
}

async fn receipt_target(shared: &SharedData, root: &Path, channel: u64) -> Value {
    let target = target(root, "fixture-pane", "incarnation-1");
    super::terminal::bound_session_name(shared, channel, &target).await;
    target
}

fn target(root: &Path, logical: &str, execution: &str) -> Value {
    json!({"host":"herdr_core", "root":root, "owner":logical, "execution_nonce":execution})
}

async fn receipt_primary(
    shared: &Arc<SharedData>,
    root: &Path,
    channel: u64,
    origin: &str,
) -> (Fixture, AttemptId, EffectOwner, TurnKey, Arc<CancelToken>) {
    let mut run = b2b_context(channel, channel + 1);
    run.input_origin_ids = vec![origin.into()];
    let (f, id, owner) = effect_fixture_with_context(
        shared,
        &root.join(format!("runtime/receipt-{channel}.json")),
        channel,
        run.user_msg_id,
        true,
        receipt_target(shared, root, channel).await,
        Some(run.stored()),
    )
    .await;
    let (turn, token) = b2b_active(&f, shared).await;
    (f, id, owner, turn, token)
}

fn primary_rows(f: &Fixture, close: bool) -> File {
    let mut transcript = File::create(&f.ticket.source.as_ref().unwrap().transcript).unwrap();
    let mut reply = answer("answer", "the native answer");
    reply["message"]["usage"] = json!({"input_tokens":7, "cache_creation_input_tokens":11,
        "cache_read_input_tokens":13, "output_tokens":42});
    writeln!(transcript, "{}\n{reply}", user("own", FRAME)).unwrap();
    if close {
        writeln!(transcript, "{CLOSE}").unwrap();
    }
    transcript
}

async fn receipts(pool: &sqlx::PgPool, turn: TurnKey) -> Vec<(Vec<String>, Option<String>)> {
    sqlx::query_as("SELECT consumed_origin_ids, terminal_outcome FROM turns WHERE turn_id = $1")
        .bind(crate::db::turns::discord_turn_id(
            turn.channel_id.get(),
            turn.user_msg_id,
        ))
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn tokens(pool: &sqlx::PgPool, turn: TurnKey) -> [i64; 4] {
    sqlx::query_scalar::<_, Vec<i64>>(
        "SELECT ARRAY[input_tokens, cache_create_tokens, cache_read_tokens, output_tokens]::BIGINT[]
         FROM turns WHERE turn_id = $1",
    )
    .bind(crate::db::turns::discord_turn_id(
        turn.channel_id.get(),
        turn.user_msg_id,
    ))
    .fetch_one(pool)
    .await
    .unwrap()
    .try_into()
    .unwrap()
}

fn settled_origins(turn: TurnKey, origin: &str) -> Vec<String> {
    let delivery =
        crate::db::turns::discord_delivery_origin(turn.channel_id.get(), turn.user_msg_id);
    vec![origin.into(), delivery]
}

fn completed(turn: TurnKey, origin: &str) -> Vec<(Vec<String>, Option<String>)> {
    vec![(settled_origins(turn, origin), Some("completed".into()))]
}

async fn assert_receipt_debt(owner: &EffectOwner, id: &AttemptId, turn: TurnKey, origin: &str) {
    let state = owner.lock().await;
    assert!(matches!(
        state.settlement().attempt(id).unwrap().phase,
        AttemptPhase::OutcomeCommitted { .. }
    ));
    let claim = state.settlement().effect_claim(id).unwrap();
    assert_eq!(claim.step(), EffectStep::TerminalReceipt);
    assert_eq!(claim.capture().origins, settled_origins(turn, origin));
}

async fn registered_primary(
    shared: &Arc<SharedData>,
    root: &Path,
    channel: u64,
    origin: &str,
) -> (Fixture, AttemptId, EffectOwner) {
    let message = channel + 1;
    let mut run = b2b_context(channel, message);
    run.input_origin_ids = vec![origin.into()];
    effect_fixture_with_context(
        shared,
        &root.join(format!("runtime/registered-{channel}.json")),
        channel,
        message,
        true,
        receipt_target(shared, root, channel).await,
        Some(run.stored()),
    )
    .await
}

#[tokio::test]
async fn native_completion_persists_confirmed_origins_without_a_projection_pg() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);

    let channel = 940_000_000_008_289;
    let message = channel + 1;
    let origin = "dlg:8289:registered";
    let (f, id, owner) = registered_primary(&shared, &root, channel, origin).await;
    let (turn, _actor) = b2b_active(&f, &shared).await;
    primary_rows(&f, true);
    let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
    native_poll(&mut capture, &shared).await;
    retired(&owner, &id, ResultKind::Executed).await;
    let saved = receipts(&pool, turn).await;
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].1.as_deref(), Some("completed"));
    assert!(saved[0].0.contains(&origin.to_owned()));
    assert!(
        saved[0]
            .0
            .contains(&crate::db::turns::discord_delivery_origin(channel, message))
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_failed_claude_turn_is_stored_as_failed_pg() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);

    let channel = 940_000_000_008_651;
    let origin = "dlg:8651:failed";
    let (f, _, _owner) = registered_primary(&shared, &root, channel, origin).await;
    let (turn, _actor) = b2b_active(&f, &shared).await;
    let error = json!({"type":"assistant", "uuid":"error", "sessionId":"native",
        "isApiErrorMessage":true, "error":"authentication_failed",
        "message":{"id":"error", "role":"assistant",
            "content":[{"type":"text", "text":"Please run /login"}]}});
    let mut transcript = File::create(&f.ticket.source.as_ref().unwrap().transcript).unwrap();
    writeln!(transcript, "{}\n{error}\n{CLOSE}", user("own", FRAME)).unwrap();
    let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
    native_poll(&mut capture, &shared).await;
    let saved = receipts(&pool, turn).await;
    pool.close().await;
    db.drop().await;
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].1.as_deref(), Some("failed"));
    for consumed in [
        origin.to_owned(),
        crate::db::turns::discord_delivery_origin(channel, channel + 1),
    ] {
        assert!(saved[0].0.contains(&consumed), "{consumed}: {saved:?}");
    }
}

#[tokio::test]
async fn native_receipt_includes_only_the_paste_consumed_in_the_primary_run_pg() {
    use super::native_redesign_red::r3_reserve_at;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    shared
        .turn_view_reconciler
        .record_test_reactions(Arc::new(poise::serenity_prelude::Http::new("")));
    let channel = 940_000_000_008_300;
    let origin = "dlg:8289:joined";
    let (f, id, owner) = registered_primary(&shared, &root, channel, origin).await;
    let (turn, _actor) = b2b_active(&f, &shared).await;
    let mut source = f.ticket.source.clone().unwrap();
    let mut file = File::create(&source.transcript).unwrap();
    writeln!(file, "{}", user("own", FRAME)).unwrap();
    source.offset = file.metadata().unwrap().len();
    let mut attempts = Vec::new();
    for (offset, body) in [(2, "joined paste"), (3, "not consumed")] {
        let (attempt, key) = r3_reserve_at(
            &shared,
            channel,
            (channel + offset, body, None),
            &format!("paste-{offset}"),
            &source,
            false,
            true,
        )
        .await;
        shared
            .restart
            .native_channel_owners
            .get()
            .unwrap()
            .bind_source(channel, &attempt, source.clone(), 1)
            .await
            .unwrap();
        r3_keyed(&shared, channel, &attempt, &key).await;
        attempts.push(attempt);
    }
    let peer = &attempts[0];
    absorption_before_close(&mut file, "joined paste");
    let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
    native_poll(&mut capture, &shared).await;
    assert_eq!(owned_receipts(&owner, peer).await, ["own-command"]);
    writeln!(file, "{CLOSE}").unwrap();
    let through = file.metadata().unwrap().len();
    let (ticket, revision) = {
        let mut store = owner.lock().await;
        let ticket = store.native_ticket(peer).unwrap();
        let before = store.settlement().revision();
        store.advance_source(peer, &ticket, through).await.unwrap();
        assert!(store.settlement().revision() > before);
        (ticket, store.settlement().revision())
    };
    assert!(receipts(&pool, turn).await.is_empty());
    {
        let mut store = owner.lock().await;
        store.advance_source(peer, &ticket, through).await.unwrap();
        assert_eq!(store.settlement().revision(), revision);
    }
    native_poll(&mut capture, &shared).await;
    retired(&owner, peer, ResultKind::Executed).await;
    let mut saved = receipts(&pool, turn).await;
    assert_eq!(
        saved.len(),
        1,
        "confirmed primary rows {:?}",
        owned_receipts(&owner, &id).await
    );
    retired(&owner, &id, ResultKind::Executed).await;
    saved[0].0.sort();
    let mut expected = vec![
        origin.to_owned(),
        crate::db::turns::discord_delivery_origin(channel, channel + 1),
        crate::db::turns::discord_delivery_origin(channel, channel + 2),
    ];
    expected.sort();
    assert_eq!(saved, vec![(expected, Some("completed".into()))]);
    reactions_drained(&owner).await;
    let joined = shared
        .turn_view_reconciler
        .ops()
        .into_iter()
        .filter(|op| op.add && op.emoji == '➕')
        .map(|op| (op.target.channel_id.get(), op.target.message_id.get()))
        .collect::<Vec<_>>();
    assert_eq!(joined, [(channel, channel + 2)]);
    let mut completed = shared
        .turn_view_reconciler
        .ops()
        .into_iter()
        .filter(|op| op.add && op.emoji == '✅')
        .map(|op| (op.target.channel_id.get(), op.target.message_id.get()))
        .collect::<Vec<_>>();
    completed.sort_unstable();
    assert_eq!(completed, [(channel, channel + 1), (channel, channel + 2)]);
    let queue = shared
        .mailbox(turn.channel_id)
        .v2_request(|slot| slot.as_ref().unwrap().json())
        .await
        .unwrap();
    let retained: Vec<_> = queue["retained_inputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["input"]["identity"]["primary"].as_u64().unwrap())
        .collect();
    assert_eq!(retained, [channel + 3]);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_completion_commits_its_origin_before_releasing_the_turn_pg() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    let (channel, origin) = (8289001, "dlg:8289:native");
    let (f, id, owner, turn, token) = receipt_primary(&shared, &root, channel, origin).await;
    primary_rows(&f, true);
    let mut latch = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO turns (turn_id, channel_id, started_at, finished_at) VALUES ($1, $2, NOW(), NOW())")
        .bind(crate::db::turns::discord_turn_id(channel, turn.user_msg_id))
        .bind(channel.to_string())
        .execute(&mut *latch).await.unwrap();
    let live = shared.clone();
    let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
    let publishing = tokio::spawn(async move { native_poll(&mut capture, &live).await });
    poll_within(
        async || {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database()
                 AND wait_event_type = 'Lock' AND query LIKE 'INSERT INTO turns%'",
            )
            .fetch_one(&pool)
            .await
            .map_err(|error| error.to_string())?;
            (waiting > 0)
                .then_some(())
                .ok_or_else(|| "terminal receipt has not reached PG".to_string())
        },
        WAIT_CAP,
        "exact terminal receipt PG latch",
    )
    .await
    .unwrap();
    assert_receipt_debt(&owner, &id, turn, origin).await;
    assert!(Arc::ptr_eq(
        &shared
            .mailbox(turn.channel_id)
            .snapshot()
            .await
            .cancel_token
            .unwrap(),
        &token
    ));
    assert!(receipts(&pool, turn).await.is_empty());
    let mut hosted =
        crate::db::dispatched_sessions::hosted_execution::test_support::owner(&channel.to_string());
    hosted.discord_token_hash = shared.token_hash.clone();
    token.bind_claude_tmux_session(&hosted.logical_key);
    let interrupt = token.prepare_hosted_interrupt(ProviderKind::Claude, &hosted);
    let stopped = {
        let _switch = Switch::on();
        begin_user_stop(&shared, &ProviderKind::Claude, turn.channel_id, "!stop").await
    };
    assert!(
        matches!(stopped, CommandStop::NoActiveTurn),
        "first stop on a settled turn: {}",
        match stopped {
            CommandStop::Hosted(stop) => stop.reply(),
            _ => "not a Hosted reply",
        }
    );
    assert!(
        !interrupt
            .user_stop
            .load(std::sync::atomic::Ordering::SeqCst)
    );

    latch.rollback().await.unwrap();
    tokio::time::timeout(WAIT_CAP, publishing)
        .await
        .unwrap()
        .unwrap();
    retired(&owner, &id, ResultKind::Executed).await;
    assert_eq!(receipts(&pool, turn).await, completed(turn, origin));
    pool.close().await;
    db.drop().await;
}

async fn receipt_outage(pool: &sqlx::PgPool, down: bool) {
    let sql = if down {
        "CREATE FUNCTION i8289_down() RETURNS trigger LANGUAGE plpgsql AS
            $$ BEGIN RAISE EXCEPTION 'pg down'; END $$;
            CREATE TRIGGER i8289_down BEFORE INSERT OR UPDATE ON turns
            FOR EACH ROW EXECUTE FUNCTION i8289_down();"
    } else {
        "DROP TRIGGER i8289_down ON turns"
    };
    sqlx::raw_sql(sql).execute(pool).await.unwrap();
}

#[tokio::test]
async fn native_receipt_debt_survives_restart_without_holding_boot_pg() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let live = r3_boot(&root, &authority, &pool, 1);
    let (channel, origin) = (8289002, "dlg:8289:restart");
    let (f, id, owner, turn, _) = receipt_primary(&live, &root, channel, origin).await;
    primary_rows(&f, true);
    receipt_outage(&pool, true).await;
    let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
    native_poll(&mut capture, &live).await;
    assert_receipt_debt(&owner, &id, turn, origin).await;
    drop(owner);
    stop_shared(live).await;
    for (generation, down) in [(2, true), (3, false)] {
        if !down {
            receipt_outage(&pool, false).await;
        }
        let shared = r3_boot(&root, &authority, &pool, generation);
        let owner = active_owner(&shared, channel).await;
        {
            let store = owner.lock().await;
            let settlement = store.settlement();
            assert_eq!(settlement.epoch(), generation);
            assert!(settlement.pending_effects().any(|(key, _)| *key == id));
        }
        let mut capture = SupplyCapture::new(&f, &root.join(format!("writer-{generation}")), true);
        native_poll(&mut capture, &shared).await;
        if down {
            assert_receipt_debt(&owner, &id, turn, origin).await;
            assert!(receipts(&pool, turn).await.is_empty());
        } else {
            retired(&owner, &id, ResultKind::Executed).await;
        }
        stop_shared(shared).await;
    }
    assert_eq!(receipts(&pool, turn).await, completed(turn, origin));
    pool.close().await;
    db.drop().await;
}

fn tracked_writer(channel: u64) -> Owing {
    use crate::services::tui_o::writer::host::{OwedView, process_readiness};
    let owing = Owing::default();
    process_readiness().track_owed_for_test(
        channel,
        OwedView {
            published: owing.published.subscribe(),
            demand: owing.demand.clone(),
        },
    );
    owing
}

fn owes_nothing(owing: Owing) -> tokio::task::JoinHandle<()> {
    use crate::services::tui_o::writer::actor::Undelivered;
    tokio::spawn(async move {
        loop {
            if owing.demand.wanted() {
                owing.published.send_replace(Some(Undelivered {
                    asked: owing.demand.asked(),
                    ..Undelivered::default()
                }));
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
}

#[tokio::test]
async fn an_unfinished_turn_looks_its_session_up_once_and_an_idle_channel_never_pg() {
    use crate::server::routes::stats::memento_feedback_stats_pg_tests::count_statements;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    shared
        .turn_view_reconciler
        .record_test_reactions(Arc::new(poise::serenity_prelude::Http::new("")));
    let rig = SessionFixture::start();
    let _registry = rig.register();
    let channel = 940_000_000_009_054;
    super::terminal::running_fixture(&pool, &shared, &rig, channel, "incarnation-1", None).await;
    let (f, id, owner) = effect_fixture_with_context(
        &shared,
        &root.join("runtime/lookups.json"),
        channel,
        channel + 1,
        true,
        target(rig.socket(), "fixture-pane", "incarnation-1"),
        Some(b2b_context(channel, channel + 1).stored()),
    )
    .await;
    let (_turn, _actor) = b2b_active(&f, &shared).await;
    let mut transcript = primary_rows(&f, false);
    let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
    native_poll(&mut capture, &shared).await;
    assert!(!owned_receipts(&owner, &id).await.is_empty());

    let port = port(channel, shared.clone(), capture.bindings.clone());
    let checked = async || {
        let before = rig.reads();
        let ((), statements) = count_statements(port.inner.retry()).await;
        (statements, rig.reads() - before)
    };
    let sessions = async |from: &str, to: &str| {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "ALTER TABLE {from} RENAME TO {to}"
        )))
        .execute(&pool)
        .await
        .unwrap();
    };
    let owned_by = async |owner: u64| {
        sqlx::query(
            "UPDATE sessions SET hosted_execution =
                jsonb_set(hosted_execution, '{owner,channel_id}', to_jsonb($1::text))",
        )
        .bind(owner.to_string())
        .execute(&pool)
        .await
        .unwrap();
    };
    let asked_again = async |reason: &str| {
        poll_within(
            async || match checked().await {
                (0, _) => Err("the row is not asked for again yet".to_owned()),
                _ => Ok(()),
            },
            WAIT_CAP,
            reason,
        )
        .await
        .unwrap();
    };
    assert!(port.inner.retry_pending());
    owned_by(channel + 7).await;
    let (contested, _) = checked().await;
    assert!(contested > 0, "a new execution's row is asked for");
    for tick in 1..=2 {
        assert_eq!(checked().await, (0, 0), "contested row tick {tick}");
    }
    owned_by(channel).await;
    sessions("sessions", "sessions_away").await;
    asked_again("a contested row is read again").await;
    for tick in 1..=2 {
        assert_eq!(checked().await, (0, 0), "unread row tick {tick}");
    }
    sessions("sessions_away", "sessions").await;
    asked_again("a failed row read is retried").await;
    let (started, entered) = oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    rig.core.world().before_read = Some(Box::new(move || {
        started.send(()).unwrap();
        adk_test_support::test_support::wait::recv_within(&blocked, WAIT_CAP);
    }));
    let other = async {
        entered.await.unwrap();
        shared
            .mailbox(ChannelId::new(channel + 2))
            .try_snapshot()
            .await
            .unwrap()
    };
    let mut retry = port.inner.retry();
    let progressed = tokio::select! {
        biased;
        () = &mut retry => false,
        _ = adk_test_support::test_support::wait::await_within(other, WAIT_CAP) => true,
    };
    release.send(()).unwrap();
    assert!(
        progressed,
        "another channel must answer while exit detection waits"
    );
    retry.await;
    for tick in 1..=2 {
        let (rows, reads) = checked().await;
        assert_eq!(rows, 0, "running tick {tick}");
        assert_eq!(reads, 2, "running tick {tick}");
    }

    let writer = owes_nothing(tracked_writer(channel));
    let snapshots = || rig.reads();
    rig.end();
    sessions("sessions", "sessions_away").await;
    for attempt in 1..=2 {
        let world = rig.core.shared_world();
        rig.core.world().before_read = Some(Box::new(move || {
            world.lock().unwrap().miss_one = true;
        }));
        let asked = snapshots();
        poll_within(
            async || match checked().await {
                (0, 1..=2) => Ok(()),
                (0, 0) => Err("the exit is not checked again yet".to_owned()),
                read => panic!("exit attempt {attempt} read {read:?}"),
            },
            WAIT_CAP,
            "an unproven exit is checked again",
        )
        .await
        .unwrap();
        for tick in 1..=2 {
            assert_eq!(checked().await, (0, 0), "attempt {attempt} tick {tick}");
        }
        poll_within(
            async || {
                (snapshots() > asked + 1)
                    .then_some(())
                    .ok_or_else(|| "missing confirmation probe".to_owned())
            },
            WAIT_CAP,
            "an unproven exit asks Hosted without its row being read again",
        )
        .await
        .unwrap();
    }
    sessions("sessions_away", "sessions").await;
    rig.core.world().sessions[0].live = true;
    writer.abort();

    writeln!(transcript, "{CLOSE}").unwrap();
    native_poll(&mut capture, &shared).await;
    retired(&owner, &id, ResultKind::Executed).await;
    reactions_drained(&owner).await;
    assert!(!port.inner.retry_pending(), "an idle channel is not timed");
    assert_eq!(checked().await, (0, 0), "an idle channel");
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn an_input_that_arrives_while_an_exit_waits_for_output_is_not_ended_with_it_pg() {
    use super::native_redesign_red::{r3_context, r3_reserve_at};
    use super::terminal::{hosted_row, install_next_execution};
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedCasOutcome, HostedRecord, retire_pg,
    };
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    shared
        .turn_view_reconciler
        .record_test_reactions(Arc::new(poise::serenity_prelude::Http::new("")));
    let rig = SessionFixture::start();
    let _registry = rig.register();
    let channel = 940_000_000_009_055;
    super::terminal::ended_fixture(&pool, &shared, &rig, channel, "running").await;
    let (f, ended, owner) = effect_fixture_with_context(
        &shared,
        &root.join("runtime/arrival.json"),
        channel,
        channel + 1,
        true,
        target(rig.socket(), "fixture-pane", "running"),
        Some(b2b_context(channel, channel + 1).stored()),
    )
    .await;
    let capture = SupplyCapture::new(&f, &root.join("writer"), true);
    let port = port(channel, shared.clone(), capture.bindings.clone());
    let owing = tracked_writer(channel);
    port.inner.retry().await;

    let row = hosted_row(&shared, &pool, channel).await;
    let HostedRecord::Known(record) = &row.record else {
        panic!("{row:?}")
    };
    assert_eq!(
        retire_pg(&pool, &row, &record.owner, &record.execution_nonce).await,
        Ok(HostedCasOutcome::Written)
    );
    install_next_execution(&shared, &pool, channel).await;
    let mut source = f.ticket.source.clone().unwrap();
    source.target["execution_nonce"] = "next-execution".into();
    let context = r3_context(channel, channel + 2, "next input", &source);
    let input = (channel + 2, "next input", context);
    let (next, key) = r3_reserve_at(&shared, channel, input, "next", &source, true, true).await;
    r3_keyed(&shared, channel, &next, &key).await;

    let writer = owes_nothing(owing);
    crate::services::tui_o::writer::host::drained(channel, WAIT_CAP)
        .await
        .unwrap();
    poll_within(
        async || {
            port.inner.retry().await;
            let state = owner.lock().await;
            let settlement = state.settlement();
            let phase = &settlement.attempt(&ended).unwrap().phase;
            (settlement.native_control_ends(&ended) || !matches!(phase, AttemptPhase::Keyed { .. }))
                .then_some(())
                .ok_or_else(|| format!("{phase:?}"))
        },
        WAIT_CAP,
        "the exited execution's own input ends",
    )
    .await
    .unwrap();
    let state = owner.lock().await;
    let settlement = state.settlement();
    let phase = &settlement.attempt(&next).unwrap().phase;
    assert!(
        matches!(phase, AttemptPhase::Keyed { .. }) && !settlement.native_control_ends(&next),
        "the input that arrived meanwhile keeps running: {phase:?}"
    );
    drop(state);
    writer.abort();
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn an_exit_with_an_unbound_input_beside_the_cut_transcript_ends_its_turn_pg() {
    use super::native_redesign_red::{r3_context, r3_reserve_at};
    use super::terminal::{ended_fixture, serve_writer, settled_by_its_writer};
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    shared
        .turn_view_reconciler
        .record_test_reactions(Arc::new(poise::serenity_prelude::Http::new("")));
    let rig = SessionFixture::start();
    let _registry = rig.register();
    let channel = 940_000_000_009_056;
    ended_fixture(&pool, &shared, &rig, channel, "running").await;
    rig.core.world().sessions[0].live = true;
    let (f, id, owner) = effect_fixture(
        &shared,
        &root.join("runtime/unbound.json"),
        channel,
        true,
        target(rig.socket(), "fixture-pane", "running"),
    )
    .await;
    let (_turn, _actor) = b2b_active(&f, &shared).await;
    let source = f.ticket.source.clone().unwrap();
    let mut transcript = File::create(&source.transcript).unwrap();
    writeln!(transcript, "{}", user("own", FRAME)).unwrap();
    let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
    native_poll(&mut capture, &shared).await;
    assert!(!owned_receipts(&owner, &id).await.is_empty());

    let context = r3_context(channel, channel + 2, "next input", &source);
    let input = (channel + 2, "next input", context);
    let (unbound, key) =
        r3_reserve_at(&shared, channel, input, "a-next", &source, true, true).await;
    r3_keyed(&shared, channel, &unbound, &key).await;
    assert!(unbound < id, "the unbound input is listed first");

    let finish_writer = serve_writer(
        channel,
        &shared,
        ShadowProvider::Claude,
        capture.writer,
        capture.bindings,
    );
    crate::services::tui_o::writer::host::drained(channel, WAIT_CAP)
        .await
        .unwrap();
    write!(transcript, "{{\"type\":\"").unwrap();
    rig.end();
    settled_by_its_writer(&owner, &id).await;
    finish_writer().await;
    retired(&owner, &id, ResultKind::Cancelled).await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_mark_discord_refuses_is_not_asked_for_every_second_pg() {
    use crate::services::discord::turn_view_reconciler::TurnViewDelivery;
    use crate::services::tui_o::writer::binding::ChannelBindingLog;
    use crate::services::turn_orchestrator::native_settlement::{Delivery, DeliveryEvent};
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    let view = &shared.turn_view_reconciler;
    view.record_test_reactions(Arc::new(poise::serenity_prelude::Http::new("")));
    view.queue_test_deliveries(vec![TurnViewDelivery::Failed]);
    let channel = crate::test_support::synthetic_channel_id();
    let owners = shared.restart.native_channel_owners.get().unwrap();
    let owner = owners.channel(channel).await.unwrap();
    let delivery = Delivery {
        channel,
        primary: channel + 1,
        execution: "claude".into(),
        evidence: "answer".into(),
        messages: [channel + 1].into(),
        stopped: false,
    };
    for event in [
        DeliveryEvent::Import(delivery.clone()),
        DeliveryEvent::Receipt(delivery),
    ] {
        owner.lock().await.delivery_event(event).await.unwrap();
    }
    let bindings = Arc::new(ChannelBindingLog::new(channel, ShadowProvider::Claude));
    let port = port(channel, shared.clone(), bindings);
    assert!(port.inner.retry_pending());
    port.inner.retry().await;
    poll_within(
        async || {
            (!view.ops().is_empty())
                .then_some(())
                .ok_or_else(|| "no request yet".to_owned())
        },
        WAIT_CAP,
        "the owed mark is asked for",
    )
    .await
    .unwrap();
    for tick in 1..=2 {
        assert!(!port.inner.retry_pending(), "tick {tick} leaves it alone");
        port.inner.retry().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let owed = owner.lock().await.pending_reactions();
        assert_eq!(owed.len(), 1, "tick {tick} asked again");
    }
    poll_within(
        async || {
            if port.inner.retry_pending() {
                port.inner.retry().await;
            }
            let owed = owner.lock().await.pending_reactions();
            owed.is_empty()
                .then_some(())
                .ok_or_else(|| format!("owed reactions: {owed:?}"))
        },
        WAIT_CAP,
        "the refused mark is asked for again later",
    )
    .await
    .unwrap();
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_failed_agy_reaction_is_retried_and_a_deleted_message_is_not_pg() {
    use crate::services::discord::turn_finalizer::active_supply::drain_agy_at_boot;
    use crate::services::discord::turn_view_reconciler::TurnViewDelivery::{
        self, Failed, FailedPermanent,
    };
    use crate::services::turn_orchestrator::native_settlement::{Delivery, DeliveryEvent};
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = crate::test_support::synthetic_channel_id();
    let boot = |generation| {
        let mut shared = r3_boot(&root, &authority, &pool, generation);
        Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Antigravity;
        shared
            .turn_view_reconciler
            .record_test_reactions(Arc::new(poise::serenity_prelude::Http::new("")));
        shared
    };
    let requests = |shared: &SharedData, message: u64| {
        let ops = shared.turn_view_reconciler.ops();
        ops.iter()
            .filter(|op| op.target.message_id.get() == message)
            .count()
    };
    let answered =
        async |shared: &Arc<SharedData>, message: u64, first: Option<TurnViewDelivery>| {
            shared
                .turn_view_reconciler
                .queue_test_deliveries(first.into_iter().collect());
            let owners = shared.restart.native_channel_owners.get().unwrap();
            let owner = owners.channel(channel).await.unwrap();
            let delivery = Delivery {
                channel,
                primary: message,
                execution: "agy".into(),
                evidence: format!("answer-{message}"),
                messages: [message].into(),
                stopped: false,
            };
            let import = DeliveryEvent::Import(delivery.clone());
            owner.lock().await.delivery_event(import).await.unwrap();
            let committed = owner.clone().receipt_committed(shared, Some(delivery));
            committed.await.unwrap();
            poll_within(
                async || {
                    (requests(shared, message) > 0)
                        .then_some(())
                        .ok_or_else(|| "no request yet".to_owned())
                },
                WAIT_CAP,
                "the answer marks its input",
            )
            .await
            .unwrap();
            owner
        };
    let shared = boot(1);
    let owner = answered(&shared, channel + 1, Some(Failed)).await;
    assert_eq!(owner.lock().await.pending_reactions().len(), 1);
    let failed = requests(&shared, channel + 1);
    answered(&shared, channel + 2, None).await;
    reactions_drained(&owner).await;
    assert!(
        requests(&shared, channel + 1) > failed,
        "the next answer retries the failed mark"
    );
    answered(&shared, channel + 3, Some(FailedPermanent)).await;
    reactions_drained(&owner).await;
    let deleted = requests(&shared, channel + 3);
    answered(&shared, channel + 4, Some(Failed)).await;
    assert_eq!(requests(&shared, channel + 3), deleted, "asked once");
    let owed = owner.lock().await.pending_reactions();
    assert_eq!(owed.len(), 1, "{owed:?}");
    assert_eq!(owed[0].1, channel + 4);
    drop(owner);
    stop_shared(shared).await;

    let shared = boot(2);
    drain_agy_at_boot(&shared);
    let owners = shared.restart.native_channel_owners.get().unwrap();
    reactions_drained(&owners.channel(channel).await.unwrap()).await;
    assert!(
        requests(&shared, channel + 4) > 0,
        "boot retries the failed mark"
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_restart_after_the_answer_clears_the_hourglass_without_another_input_pg() {
    use crate::services::discord::turn_finalizer::active_supply::resume_at_boot;
    use crate::services::discord::turn_view_reconciler::{TurnViewDelivery, TurnViewReconciler};
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut live = r3_boot(&root, &authority, &pool, 1);
    Arc::get_mut(&mut live).unwrap().turn_view_reconciler =
        TurnViewReconciler::with_test_deliveries(vec![TurnViewDelivery::Failed; 16]);
    let channel = crate::test_support::synthetic_channel_id();
    let origin = "dlg:8487:restart";
    let (f, id, owner, turn, _) = receipt_primary(&live, &root, channel, origin).await;
    primary_rows(&f, true);
    let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
    native_poll(&mut capture, &live).await;
    retired(&owner, &id, ResultKind::Executed).await;
    assert_eq!(receipts(&pool, turn).await, completed(turn, origin));
    assert_eq!(owner.lock().await.pending_reactions().len(), 1);
    drop(owner);
    stop_shared(live).await;

    let shared = r3_boot(&root, &authority, &pool, 2);
    resume_at_boot(shared.clone(), channel);
    let settled = poll_within(
        async || {
            let ops = shared.turn_view_reconciler.ops();
            let done = |emoji, add| {
                ops.iter().any(|op| {
                    (op.target.message_id.get(), op.emoji, op.add) == (turn.user_msg_id, emoji, add)
                })
            };
            let owed = !active_owner(&shared, channel)
                .await
                .lock()
                .await
                .pending_reactions()
                .is_empty();
            (done('⏳', false) && done('✅', true) && !owed)
                .then_some(())
                .ok_or(format!("{ops:?}"))
        },
        Duration::from_secs(10),
        "boot settles the answered input's reaction",
    )
    .await;
    pool.close().await;
    db.drop().await;
    settled.unwrap();
}

#[tokio::test]
async fn native_result_settles_once_across_restart_without_a_row_pg() {
    for down in [false, true] {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let root = runtime.path().canonicalize().unwrap();
        let authority =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let live = r3_boot(&root, &authority, &pool, 1);
        let (channel, origin) = (940_000_000_008_290, "dlg:8289:marked");
        let (f, id, owner) = registered_primary(&live, &root, channel, origin).await;
        let (turn, _actor) = b2b_active(&f, &live).await;
        let mut expected = vec![
            origin.to_owned(),
            crate::db::turns::discord_delivery_origin(channel, channel + 1),
        ];
        expected.sort();
        let mut transcript = primary_rows(&f, false);
        let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
        native_poll(&mut capture, &live).await;
        assert_eq!(owned_receipts(&owner, &id).await, ["own"]);
        if down {
            receipt_outage(&pool, true).await;
        }
        writeln!(transcript, "{CLOSE}").unwrap();
        native_poll(&mut capture, &live).await;
        if down {
            assert!(receipts(&pool, turn).await.is_empty());
            receipt_outage(&pool, false).await;
        } else {
            retired(&owner, &id, ResultKind::Executed).await;
            let mut saved = receipts(&pool, turn).await;
            assert_eq!(saved.len(), 1);
            saved[0].0.sort();
            assert_eq!(saved, vec![(expected.clone(), Some("completed".into()))]);
        }
        drop(owner);
        stop_shared(live).await;

        let shared = r3_boot(&root, &authority, &pool, 2);
        let owner = active_owner(&shared, channel).await;
        let mut replay = SupplyCapture::new(&f, &root.join("writer-boot"), true);
        native_poll(&mut replay, &shared).await;
        retired(&owner, &id, ResultKind::Executed).await;
        let mut saved = receipts(&pool, turn).await;
        assert_eq!(saved.len(), 1);
        saved[0].0.sort();
        assert_eq!(saved, vec![(expected.clone(), Some("completed".into()))]);
        assert_eq!(tokens(&pool, turn).await, [7, 11, 13, 42]);
        pool.close().await;
        db.drop().await;
    }
}

use crate::services::claude_tui::hook_server::observation_ingress::tests::{Ingress, claude, uuid};
use crate::services::discord::{self, queue_io::input_owner::admission};
use crate::services::session_host::session_fixture_tests::{KEY, NODE, PANE, SessionFixture};
use crate::services::tui_o::writer::host;
use crate::services::tui_prompt_dedupe::{binding_context::PreparedIncarnation, binding_events};
use adk_test_support::test_support::wait::{WAIT_CAP, poll_within};
use std::sync::atomic::Ordering;

const CHANNEL: u64 = 9_054_401;
const LABEL: &str = "receipt-kickoff";
const ORIGINAL: &str = "C 원문 그대로 전달";

#[test]
fn an_old_receipt_beside_a_not_sent_sibling_does_not_hold_the_next_turn_open_pg() {
    run_receipt_kickoff(false);
}

#[test]
fn a_refused_turn_runs_the_input_waiting_behind_it_pg() {
    run_receipt_kickoff(true);
}

fn run_receipt_kickoff(refused: bool) {
    use crate::config::TestEnvVarGuard as Guard;
    use crate::services::hosted_admission;
    use crate::services::tui_o::{
        channel_policy::{Adoption, BootChannels},
        cutover::test_override,
    };

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let _home = Guard::set_path_after_shared_test_env_lock("CLAUDE_CONFIG_DIR", runtime.path());
    let _ingress = Ingress::new();
    let rig = SessionFixture::start();
    let _registry = rig.register();
    let bin = runtime.path().join("claude");
    std::fs::write(&bin, "#!/bin/sh\necho '2.1.0 (Claude Code)'\n").unwrap();
    std::fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let _bin = Guard::set_path_after_shared_test_env_lock("AGENTDESK_CLAUDE_PATH", &bin);
    let config: crate::config::Config = serde_json::from_value(json!({
        "server":{},"providers":{"claude":{"runtime":"tui"}},
        "agents":[{"id":"receipt","name":"Receipt","provider":"claude",
            "channels":{"claude":{"id":CHANNEL.to_string(),"name":LABEL,"runtime":"tui"}}}],
        "cluster":{"instance_id":NODE},
        "session_hosts":{"herdr_core":{"endpoints":{(KEY):{ "execution_node":NODE,"socket_path":rig.socket()}},"channels":{(CHANNEL.to_string()):KEY}}},
        "tui_o":{"writer":{"channels":[CHANNEL]},"turn":{"all_owned":false}}
    })).unwrap();
    let path = runtime.path().join("receipt-fixture.yml");
    std::fs::write(&path, serde_yaml::to_string(&config).unwrap()).unwrap();
    let _configured = Guard::set_path_after_shared_test_env_lock("AGENTDESK_CONFIG", &path);
    let _routing = Guard::set_value_after_shared_test_env_lock(
        "ADK_INTAKE_ROUTING_MODE",
        std::ffi::OsStr::new("disabled"),
    );
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    crate::config_live_reload::install(config.clone());
    let boot = BootChannels::validate(&config)
        .unwrap()
        .adopted(Adoption::Pending);
    let dir = binding_events::test_root();
    let stop = runtime.path().join("admission-stop");
    let setup = move || {
        binding_events::set_test_root(dir.as_deref());
        (
            test_override::force_boot(boot.clone()),
            hosted_admission::force_for_test(hosted_admission::Admission::new(
                true,
                Some(stop.clone()),
            )),
            crate::config::session_hosts::force_config_for_test(&config),
        )
    };
    let _guards = setup();
    thread_local! {
        static WORKER: std::cell::RefCell<Option<Box<dyn std::any::Any>>> = const { std::cell::RefCell::new(None) };
    }
    let install = rig.thread_installer();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(move || {
            install();
            WORKER.with(|slot| *slot.borrow_mut() = Some(Box::new(setup())));
        })
        .on_thread_stop(|| WORKER.with(|slot| *slot.borrow_mut() = None))
        .build()
        .unwrap()
        .block_on(receipt_kickoff(runtime.path(), &rig, refused));
}

async fn receipt_pane(
    shared: &Arc<SharedData>,
    pool: &sqlx::PgPool,
    rig: &SessionFixture,
    dir: &Path,
) -> (host::ManagedWriterHandle, oneshot::Receiver<()>, Value) {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLocation, HostedState, test_support,
    };
    use crate::services::tui_o::{
        cutover, ownership::OwnershipGate, shadow::binding_reader::source_id_for,
    };
    let channel = ChannelId::new(CHANNEL);
    let session = uuid();
    let logical = ProviderKind::Claude.build_tmux_session_name(LABEL);
    let launch =
        PreparedIncarnation::prepare("claude", &logical, Some(CHANNEL), Some(&session), false)
            .unwrap();
    let nonce = &launch.context.execution_nonce;
    let path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
        dir,
        &session,
        Some(dir),
    )
    .unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "").unwrap();
    let source = source_id_for(&session, &path).unwrap();
    let io = host::test_io::TestHost::new([(CHANNEL, source.clone())]);
    io.sessions.lock().unwrap().insert(CHANNEL, logical.clone());
    let gate = Arc::new(OwnershipGate::default());
    let mut hosts = host::start_managed(
        ShadowProvider::Claude,
        true,
        cutover::boot_ownership(),
        || host::HostParts {
            io: io.clone(),
            runtime_root: crate::config::runtime_root(),
            gate: gate.clone(),
            readiness: host::process_readiness(),
        },
    );
    gate.acquired();
    let writer = hosts.pop().unwrap();
    poll_within(
        async || {
            host::channel_accepts(CHANNEL)
                .then_some(())
                .ok_or_else(|| format!("{:?}", io.alarms.0.lock().unwrap()))
        },
        WAIT_CAP,
        "the writer accepts the next input",
    )
    .await
    .unwrap();
    discord::host_defer_gate::tests::map_channel(shared, channel, LABEL).await;
    {
        let mut core = shared.core.lock().await;
        let s = core.sessions.get_mut(&channel).unwrap();
        s.current_path = Some(dir.display().to_string());
        s.session_id = Some(session.clone());
    }
    let key =
        discord::adk_session::build_adk_session_key(shared, channel, &ProviderKind::Claude, None)
            .await
            .unwrap();
    let mut owner = test_support::owner(&CHANNEL.to_string());
    owner.logical_key = logical.clone();
    owner.owner_node = NODE.into();
    owner.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
    let mut record = test_support::record(&owner, nonce, HostedState::Bound);
    record.expected = Some(rig.expected(nonce));
    rig.core.world().sessions[0].name =
        crate::domain::provider::naming::build_hosted_session_name(CHANNEL);
    record.location = Some(HostedLocation {
        host: "herdr_core".into(),
        execution_node: NODE.into(),
        endpoint_config_key: KEY.into(),
        socket_addr: rig.socket().display().to_string(),
        named_session: crate::domain::provider::naming::build_hosted_session_name(CHANNEL),
        pane_id: PANE.into(),
    });
    sqlx::query("INSERT INTO sessions(session_key,provider,status,identity_kind,discord_token_hash,channel_id,hosted_execution) VALUES ($1,'claude','idle','discord_channel',$2,$3,$4)")
        .bind(&key).bind(&shared.token_hash).bind(CHANNEL.to_string()).bind(test_support::wire(&record)).execute(pool).await.unwrap();
    for (ext, value) in [("host_kind", "herdr_core"), ("spawn_nonce", nonce.as_str())] {
        let marker = crate::services::session_host::session_temp_path(&logical, ext);
        std::fs::write(marker, value).unwrap();
    }
    std::fs::write(
        &path,
        format!("{}\n", json!({"type":"mode","sessionId":session})),
    )
    .unwrap();
    let binding = claude(&path, &session);
    let proposal = binding_events::Proposal::for_binding_for_test(
        Some(CHANNEL),
        &logical,
        &binding,
        None,
        binding_events::CauseSource::Hook(binding_events::BindingCause::Startup),
    )
    .unwrap();
    binding_events::record_verified(&proposal, &source).unwrap();
    crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(&logical, binding);
    crate::services::claude_tui::readiness::test_support::pre_source(&logical, &path);
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    let mut answer = move |body: &str| {
        let now = chrono::Utc::now().to_rfc3339();
        for row in [
            json!({"type":"user","uuid":uuid(),"sessionId":session,"timestamp":now,"message":{"role":"user","content":body}}),
            json!({"type":"assistant","uuid":uuid(),"sessionId":session,"timestamp":now,"apiBlockIndex":0,"message":{"id":uuid(),"role":"assistant","content":[{"type":"text","text":"done"}],"stop_reason":"end_turn"}}),
            json!({"type":"system","subtype":"turn_duration","sessionId":session,"timestamp":now}),
        ] {
            writeln!(file, "{row}").unwrap();
        }
    };
    answer("prior");
    let (tx, rx) = oneshot::channel();
    let mut signal = Some(tx);
    rig.core.world().on_input = Some(Box::new(move |session| {
        answer(session.typed.last().unwrap());
        session.report("working");
        if let Some(tx) = signal.take() {
            let _ = tx.send(());
        }
    }));
    (
        writer,
        rx,
        target(Path::new(&owner.runtime_root), &owner.logical_key, nonce),
    )
}

async fn reserve_receipt(
    shared: &Arc<SharedData>,
    channel: u64,
    message: u64,
    source: &crate::domain::human_input::native_source::Source,
    frame: &str,
    primary: bool,
) -> (
    AttemptId,
    crate::services::turn_orchestrator::queued_head::v2_types::AttemptRef,
) {
    let (id, key) = super::native_redesign_red::r3_reserve_at(
        shared,
        channel,
        (
            message,
            frame,
            super::native_redesign_red::r3_context(channel, message, frame, source),
        ),
        &format!("receipt-attempt-{message}"),
        source,
        primary,
        true,
    )
    .await;
    let owners = shared.restart.native_channel_owners.get().unwrap();
    owners
        .bind_source(channel, &id, source.clone(), 1)
        .await
        .unwrap();
    (id, key)
}

async fn receipt_fixture(owner: &EffectOwner, id: &AttemptId, path: &Path) -> Fixture {
    Fixture {
        history: crate::services::tui_input::human_frame::history::v2::Registry::at(
            path.to_path_buf(),
        ),
        ticket: owner.lock().await.native_ticket(id).unwrap(),
        input: Value::Null,
    }
}

async fn receipt_kickoff(dir: &Path, rig: &SessionFixture, refused: bool) {
    use crate::services::claude_tui::owner_input;
    use crate::services::discord::shared_state::ChannelOwners;
    use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
    use crate::services::turn_orchestrator::test_support::queue_item;
    use discord::{
        queue_io::cancel_backstop_test_support as probe, tui_prompt_relay::relay_e2e::discord_mock,
    };
    use sha2::{Digest, Sha256};

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let base = dir.canonicalize().unwrap();
    let root = base.join("runtime");
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
    let mut shared = b2b_shared(Some(pool.clone()));
    let channel = ChannelId::new(CHANNEL);
    let api = discord::admin_host_guard::tests::Recorder::start().await;
    let own = Arc::get_mut(&mut shared).unwrap();
    own.restart.current_generation = 2;
    own.provider = ProviderKind::Claude;
    own.token_hash = crate::db::dispatched_sessions::hosted_execution::test_support::TOKEN.into();
    own.api_port = api.port;
    let namespace = format!("claude/{}", own.token_hash);
    let active = ActivationRoot::activate(&authority, &base, &namespace).unwrap();
    assert!(
        own.restart
            .native_channel_owners
            .set(ChannelOwners::new(active).unwrap().with_clear_ports(
                crate::services::discord::commands::control::native::clear_ports(),
            ))
            .is_ok()
    );
    shared.settings.write().await.provider = ProviderKind::Claude;
    shared.restart.reconcile_done.store(true, Ordering::Release);
    let generation = discord::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "2").unwrap();
    let mock = discord_mock::DiscordMockState::new();
    mock.allow_channel(CHANNEL);
    mock.allow_channel(CHANNEL + 10);
    mock.name_channel(CHANNEL, LABEL);
    let (proxy, gateway, server) = discord_mock::start(mock).await;
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    discord::ready_gateway_for_test(&shared, ctx);
    let (writer, entered, target) = receipt_pane(&shared, &pool, rig, dir).await;
    let mut transcript = File::create(root.join("kickoff.jsonl")).unwrap();
    let (dev, ino) =
        crate::services::tui_o::shadow::capture::file_identity(&transcript.metadata().unwrap());
    let mut source = crate::domain::human_input::native_source::Source {
        target,
        provider: "claude".into(),
        session_id: "native".into(),
        transcript: root.join("kickoff.jsonl"),
        file: [dev, ino],
        offset: 0,
        binding_watermark: None,
    };
    let mailbox = shared.mailbox(channel);
    let (sibling, sibling_key) =
        reserve_receipt(&shared, CHANNEL, CHANNEL + 2, &source, FRAME, false).await;
    let owner = active_owner(&shared, CHANNEL).await;
    let mut failed = source.target.clone();
    failed["_attempt"] = serde_json::to_value(&sibling_key).unwrap();
    let (_, proof) = owner_input::capture_scope(
        "claude".into(),
        failed,
        CHANNEL,
        Arc::new(|_| Ok(())),
        Arc::new(|_, _| Ok(())),
        Arc::new(|_| Ok(())),
        || owner_input::vetoed("fixture: no key reached the old pane"),
    );
    let proof = proof.unwrap();
    owner
        .lock()
        .await
        .confirm_no_first_key(&sibling, &proof, false)
        .await
        .unwrap();
    mailbox
        .v2_request(move |slot| slot.as_mut().unwrap().refuse_not_sent(&sibling_key, proof))
        .await
        .unwrap();
    owner.lock().await.ack_no_first_key(&sibling).await.unwrap();
    assert!(matches!(
        owner
            .lock()
            .await
            .settlement()
            .attempt(&sibling)
            .unwrap()
            .phase,
        AttemptPhase::NotSent { .. }
    ));

    let (older, old_key) =
        reserve_receipt(&shared, CHANNEL, CHANNEL + 1, &source, FRAME, false).await;
    r3_keyed(&shared, CHANNEL, &older, &old_key).await;
    let frames = root.join("unused-registry.json");
    let old = receipt_fixture(&owner, &older, &frames).await;
    slot_rows(&mut transcript);
    let completion = probe::KickoffCompletion::install(channel);
    discord::spawn_turn_completion_idle_queue_listener(shared.clone(), ProviderKind::Claude);
    completion.listener_ready(Duration::from_secs(10)).await;
    let baseline = probe::owner_wakes(channel);
    let mut capture = SupplyCapture::new(&old, &root.join("writer"), true);
    native_poll(&mut capture, &shared).await;
    absorption_rows(&mut transcript, &pasted_frame());

    let message = 1_430_000_000_009_054_404;
    let body = "새 턴 입력";
    source.offset = transcript.metadata().unwrap().len();
    let (next, next_key) = reserve_receipt(&shared, CHANNEL, message, &source, body, true).await;
    let fixture = receipt_fixture(&owner, &next, &frames).await;
    let (turn, actor) = b2b_active(&fixture, &shared).await;
    r3_keyed(&shared, CHANNEL, &next, &next_key).await;
    let http = &shared.http.cached_serenity_ctx.get().unwrap().http;
    assert!(
        discord::turn_view_reconciler::note_intake_turn_started_current(
            &shared,
            http,
            channel,
            turn.user_msg_id.into(),
            "native_input_turn_started",
        )
        .await
    );
    native_poll(&mut capture, &shared).await;
    retired(&owner, &older, ResultKind::Executed).await;
    assert_eq!(owned_receipts(&owner, &older).await, ["own-command"]);
    let submitted = chrono::Utc::now();
    let mut prompt = user("next-turn", body);
    prompt["timestamp"] = json!(submitted);
    writeln!(transcript, "{prompt}").unwrap();
    native_poll(&mut capture, &shared).await;
    assert_eq!(owned_receipts(&owner, &next).await, ["next-turn"]);
    assert!(matches!(
        owner
            .lock()
            .await
            .settlement()
            .attempt(&next)
            .unwrap()
            .phase,
        AttemptPhase::Receipted { .. }
    ));
    let original = queue_item(CHANNEL, message + 1, 7, 2, ORIGINAL);
    let admitted = admission::AdmissionTicket::new();
    assert_eq!(
        admission::admit(&mailbox, &original, admitted.clone()).await,
        admission::Admission::Accepted(admitted.clone())
    );
    assert_eq!(probe::owner_wakes(channel), baseline);
    assert!(rig.core.world().sessions[0].typed.is_empty());
    let mut events = discord::turn_completion_events::subscribe_turn_completion_events(&shared);
    let ending = if refused {
        let mut notice = user("note", "<task-notification>done</task-notification>");
        notice["origin"] = json!({"kind":"task-notification"});
        let stop = refusal("next-turn");
        let reply = answer("task-answer", "task answer");
        format!("{notice}\n{stop}\n{reply}\n{CLOSE}")
    } else {
        let answered = answer("next-answer", "the next answer");
        format!("{answered}\n{CLOSE}")
    };
    writeln!(transcript, "{ending}").unwrap();
    if refused {
        use crate::services::agent_protocol::NativeTerminalKind;
        use crate::services::claude::hosted_turn::replay_hosted_turn;
        let mut file = File::open(&source.transcript).unwrap();
        let len = file.metadata().unwrap().len();
        assert_eq!(
            replay_hosted_turn(&mut file, submitted, len).map(|(start, kind, _)| (start, kind)),
            Some((source.offset, NativeTerminalKind::Aborted))
        );
    }
    native_poll(&mut capture, &shared).await;
    if refused {
        let mut visible = std::collections::BTreeSet::new();
        for op in shared
            .turn_view_reconciler
            .ops()
            .into_iter()
            .filter(|op| op.target.message_id.get() == message)
        {
            if op.add {
                visible.insert(op.emoji);
            } else {
                visible.remove(&op.emoji);
            }
        }
        assert!(visible.is_empty(), "refused input still marked {visible:?}");
    } else {
        retired(&owner, &next, ResultKind::Executed).await;
    }

    tokio::time::timeout(WAIT_CAP, entered)
        .await
        .unwrap()
        .unwrap();
    let sent = rig.core.world().sessions[0].typed.clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].matches(ORIGINAL).count(), 1);
    assert_eq!(rig.keys().iter().filter(|k| *k == "enter").count(), 1);
    let (c_id, c_ticket) = poll_within(
        async || {
            let state = owner.lock().await;
            state
                .settlement()
                .attempts()
                .filter(|(_, attempt)| {
                    attempt.ticket.input == message + 1 && attempt.phase.may_have_sent()
                })
                .find_map(|(id, _)| Some((id.clone(), state.native_ticket(id)?)))
                .filter(|(_, ticket)| ticket.source.is_some())
                .ok_or_else(|| "C's exact source and first-key intent not durable".to_string())
        },
        WAIT_CAP,
        "C's native custody",
    )
    .await
    .unwrap();
    let actual_source = c_ticket.source.as_ref().unwrap();
    let logical = actual_source.target["owner"].as_str().unwrap();
    let execution = actual_source.target["execution_nonce"].as_str().unwrap();
    let mut actual = SupplyCapture::resume_at_scope(
        &c_ticket,
        &root.join("hosted-receipt-writer"),
        true,
        (0, hex::encode(Sha256::digest(b""))),
        actual_source.file[0],
        (logical, execution),
        |event| vec![event],
    );
    native_poll(&mut actual, &shared).await;
    retired(&owner, &c_id, ResultKind::Executed).await;
    completion.processed(1, WAIT_CAP).await;
    assert!(probe::owner_wakes(channel) > baseline);
    assert_eq!(completion.started_requests(), 0);
    poll_within(
        async || {
            let state = admission::exact_turn(&mailbox, &admitted, &original).await?;
            (state.settled() && !discord::queue_io::input_owner::drive::running_for_test(CHANNEL))
                .then_some(())
                .ok_or_else(|| format!("C: {state:?}"))
        },
        WAIT_CAP,
        "C leaves the durable queue",
    )
    .await
    .unwrap();

    let checks = |bot: &SharedData, id| {
        bot.turn_view_reconciler
            .ops()
            .iter()
            .filter(|op| op.add && op.emoji == '✅' && op.target.message_id.get() == id)
            .count()
    };
    assert!(matches!(
        owner
            .lock()
            .await
            .settlement()
            .attempt(&sibling)
            .unwrap()
            .phase,
        AttemptPhase::NotSent { .. }
    ));
    assert_eq!(checks(&shared, message), usize::from(!refused));
    assert_eq!(checks(&shared, CHANNEL + 1), 0);
    let event = events.try_recv().unwrap();
    assert!(event.queue_is_eligible() && event.turn_id == Some(message));
    let terminal = receipts(&pool, turn).await;
    let completed = |row: &(Vec<String>, Option<String>)| row.1.as_deref() == Some("completed");
    if refused {
        assert!(!terminal.iter().any(completed), "{terminal:?}");
    } else {
        assert_eq!(terminal.len(), 1);
        assert!(completed(&terminal[0]));
    }
    let snapshot = mailbox.snapshot().await;
    assert_ne!(snapshot.active_turn_nonce.as_deref(), actor.turn_nonce());
    if let Some(token) = snapshot.cancel_token {
        assert!(!Arc::ptr_eq(&actor, &token));
        assert_ne!(token.turn_nonce(), actor.turn_nonce());
        assert_eq!(snapshot.active_user_message_id.unwrap().get(), message + 1);
    }
    let pending = discord::queue_persistence_context(&shared, &ProviderKind::Claude, channel);
    let (file, ns) = crate::services::turn_orchestrator::v2_queue(&pending, channel).unwrap();
    mailbox.v2_adopt(file, ns).await.unwrap();
    native_poll(&mut capture, &shared).await;
    let mut replay = SupplyCapture::new(&old, &root.join("writer-reloaded"), true);
    native_poll(&mut replay, &shared).await;
    assert!(
        admission::exact_turn(&mailbox, &admitted, &original)
            .await
            .unwrap()
            .settled()
    );
    assert_eq!(rig.core.world().sessions[0].typed, sent);
    assert_eq!(checks(&shared, message), usize::from(!refused));
    while let Ok(event) = events.try_recv() {
        assert_ne!(event.turn_id, Some(message));
    }
    writer.stop_and_join().await.unwrap();
    let cancel = complete_independent_cancel(&shared, &base, CHANNEL + 10).await;
    assert_eq!(checks(&shared, cancel.user_msg_id), 0);
    server.abort();
    pool.close().await;
    db.drop().await;
}

async fn complete_independent_cancel(
    shared: &Arc<SharedData>,
    root: &Path,
    channel: u64,
) -> TurnKey {
    use crate::services::discord::turn_finalizer::native_effects::NativeEffectPorts;
    use crate::services::turn_orchestrator::native_settlement::{
        Command, Control, EffectCapture, EffectReason, NativeControlKind, NativeControlResult,
    };
    let (f, id, owner) = effect_fixture(
        shared,
        &root.join("runtime/cancel.json"),
        channel,
        true,
        target(root, "fixture-pane", "incarnation-1"),
    )
    .await;
    let (key, token) = b2b_active(&f, shared).await;
    let mailbox = shared.mailbox(key.channel_id);
    use crate::services::discord::session_termination::{
        TerminationResult, capture_turn, settle_captured,
    };
    let captured = capture_turn(shared, &ProviderKind::Claude, key.channel_id)
        .await
        .unwrap();
    let ordinary = settle_captured(shared, &ProviderKind::Claude, captured).await;
    assert!(matches!(ordinary, TerminationResult::Indeterminate(_)));
    let snapshot = mailbox.snapshot().await;
    assert!(Arc::ptr_eq(snapshot.cancel_token.as_ref().unwrap(), &token));
    let mut state = owner.lock().await;
    let fence = state.settlement().control_fence(&id).unwrap();
    let event = state
        .settlement()
        .request_native_control(fence.clone(), &snapshot, NativeControlKind::Terminate)
        .unwrap();
    state.commit_native_control(event).await.unwrap();
    let permit = state.claim_native_control(&fence, &snapshot).await.unwrap();
    let event = permit
        .perform(
            state.settlement(),
            &fence,
            &snapshot,
            |_| true,
            |_, kind| {
                assert_eq!(kind, NativeControlKind::Terminate);
                NativeControlResult::Ended
            },
        )
        .unwrap();
    state.commit_native_control(event).await.unwrap();
    state
        .publish_effect(
            id.clone(),
            Command::CommitControl(Control::Cancelled { row: None }),
            EffectCapture {
                joined: Vec::new(),
                row: None,
                proof: None,
                origins: Vec::new(),
                confirmed_at: chrono::Utc::now(),
                reason: EffectReason::Outcome,
            },
        )
        .await
        .unwrap();
    drop(state);
    assert!(
        NativeEffectPorts::new(shared)
            .drive(&owner, &id)
            .await
            .unwrap()
    );
    retired(&owner, &id, ResultKind::Cancelled).await;
    let terminal = receipts(shared.pg_pool.as_ref().unwrap(), key).await;
    assert_eq!(terminal.len(), 1);
    assert_eq!(terminal[0].1.as_deref(), Some("cancelled"));
    key
}

async fn codex_primary(
    pool: &sqlx::PgPool,
    root: &Path,
    channel: u64,
) -> (Arc<SharedData>, Fixture, AttemptId, EffectOwner) {
    let shared = codex_shared(pool, root, channel).await;
    let (fixture, id, owner) = registered_primary(&shared, root, channel, "dlg:8705:codex").await;
    (shared, fixture, id, owner)
}

async fn receipt_boot(
    pool: &sqlx::PgPool,
    root: &Path,
    provider: ProviderKind,
    generation: u64,
    channel: u64,
) -> Arc<SharedData> {
    let mut shared = b2b_shared(Some(pool.clone()));
    let data = Arc::get_mut(&mut shared).unwrap();
    data.provider = provider.clone();
    data.restart.current_generation = generation;
    shared.settings.write().await.provider = provider.clone();
    crate::services::discord::turn_finalizer::native_prepare::fixtures::activate(&shared, root);
    crate::services::discord::host_defer_gate::tests::map_channel(
        &shared,
        ChannelId::new(channel),
        provider.as_str(),
    )
    .await;
    shared
}

async fn codex_shared(pool: &sqlx::PgPool, root: &Path, channel: u64) -> Arc<SharedData> {
    receipt_boot(pool, root, ProviderKind::Codex, 1, channel).await
}

fn codex_prompt(file: &mut File, session: &str, started: i64) -> u64 {
    for row in [
        json!({"type":"session_meta","payload":{"id":session}}),
        json!({"type":"event_msg","timestamp":chrono::DateTime::from_timestamp_millis(started).unwrap(),
            "payload":{"type":"task_started","turn_id":"one"}}),
        json!({"type":"turn_context","payload":{"turn_id":"one","model":"gpt-native"}}),
    ] {
        writeln!(file, "{row}").unwrap();
    }
    let start = file.metadata().unwrap().len();
    let prompt = json!({"type":"response_item","payload":{"type":"message","role":"user",
        "internal_chat_message_metadata_passthrough":{"turn_id":"one"},
        "content":[{"type":"input_text","text":FRAME}]}});
    writeln!(file, "{prompt}").unwrap();
    start
}

fn codex_rollout(f: &Fixture) -> (u64, u64) {
    codex_rollout_at(f, 1_796_439_600_250)
}

fn codex_rollout_at(f: &Fixture, started: i64) -> (u64, u64) {
    let source = f.ticket.source.as_ref().unwrap();
    let mut file = File::create(&source.transcript).unwrap();
    let start = codex_prompt(&mut file, &source.session_id, started);
    let end = file.metadata().unwrap().len();
    for row in [
        json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"one",
            "item":{"type":"CommandExecution","id":"command"},
            "started_at_ms":started + 100,"completed_at_ms":started + 350}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","id":"answer",
            "phase":"final_answer","content":[{"type":"output_text","text":"codex answer"}]}}),
        json!({"type":"event_msg","payload":{"type":"token_count","info":{
            "last_token_usage":{"input_tokens":20,"cached_input_tokens":13,"output_tokens":42}}}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"one"}}),
    ] {
        writeln!(file, "{row}").unwrap();
    }
    (start, end)
}

fn codex_event(kind: &str, turn: &str) -> Value {
    json!({"type":"event_msg","payload":{"type":kind,"turn_id":turn}})
}

fn start_codex_turn(file: &mut File, session: &str, turn: &str) {
    if file.metadata().unwrap().len() == 0 {
        let meta = json!({"type":"session_meta","payload":{"id":session}});
        writeln!(file, "{meta}").unwrap();
    }
    writeln!(file, "{}", codex_event("task_started", turn)).unwrap();
}

fn codex_input(turn: &str, text: &str) -> [Value; 2] {
    [
        json!({"type":"response_item","payload":{"type":"message","role":"user",
            "content":[{"type":"input_text","text":text}],
            "internal_chat_message_metadata_passthrough":{"turn_id":turn}}}),
        json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":turn,
            "item":{"type":"UserMessage","id":format!("item-{turn}"),"client_id":"client",
                "content":[{"type":"text","text":text}]}}}),
    ]
}

fn codex_reply(turn: &str, text: &str, phase: &str) -> [Value; 2] {
    let id = format!("msg-{text}");
    [
        json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":turn,
            "item":{"type":"AgentMessage","id":id,"phase":phase,
                "content":[{"type":"Text","text":text}]}}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","id":id,
            "phase":phase,"content":[{"type":"output_text","text":text}],
            "internal_chat_message_metadata_passthrough":{"turn_id":turn}}}),
    ]
}

fn write_answer(
    shared: &SharedData,
    channel: u64,
    session: &str,
    path: &Path,
    input: &str,
    reply: &str,
) {
    let turn_id = channel.to_string();
    let mut file = File::options().append(true).open(path).unwrap();
    if shared.provider == ProviderKind::Codex {
        start_codex_turn(&mut file, session, &turn_id);
        for row in codex_input(&turn_id, input)
            .into_iter()
            .chain(codex_reply(&turn_id, reply, "final_answer"))
            .chain([codex_event("task_complete", &turn_id)])
        {
            writeln!(file, "{row}").unwrap();
        }
    } else {
        for mut row in [
            user(&turn_id, input),
            answer(&format!("reply-{channel}"), reply),
        ] {
            row["sessionId"] = json!(session);
            writeln!(file, "{row}").unwrap();
        }
        writeln!(file, "{CLOSE}").unwrap();
    }
}

pub(in crate::services::discord) async fn bound_thread_exchange(
    shared: &Arc<SharedData>,
    channel: u64,
    (logical, nonce): &(String, String),
    session: &str,
    path: &Path,
) {
    let pin = crate::services::session_host::adopted::pin_transcript(session, path).unwrap();
    let root = path.parent().unwrap();
    let source = crate::domain::human_input::native_source::Source {
        target: target(root, logical, nonce),
        provider: shared.provider.as_str().into(),
        session_id: session.into(),
        transcript: path.into(),
        file: [pin.file.0, pin.file.1],
        offset: pin.delivery_start,
        binding_watermark: None,
    };
    let input = format!("input {channel}");
    let reply = format!("answer {channel}");
    let (id, key) = reserve_receipt(shared, channel, channel + 1, &source, &input, true).await;
    r3_keyed(shared, channel, &id, &key).await;
    let owner = active_owner(shared, channel).await;
    let fixture = receipt_fixture(&owner, &id, &path.with_extension("json")).await;
    let (turn, _actor) = b2b_active(&fixture, shared).await;
    let mut capture = SupplyCapture::resume_at(
        &fixture,
        &root.join(format!("writer-{channel}")),
        true,
        pin.delivery_start,
        pin.prefix_hash,
    );
    write_answer(shared, channel, session, path, &input, &reply);
    native_poll(&mut capture, shared).await;
    native_poll(&mut capture, shared).await;
    super::native_redesign_red::publish(&mut capture)
        .await
        .unwrap();
    let posts = capture.posts.to(channel);
    assert!(
        matches!(posts.as_slice(), [text] if text.contains(&reply)),
        "{posts:?}"
    );
    let saved = receipts(shared.pg_pool.as_ref().unwrap(), turn).await;
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].1.as_deref(), Some("completed"));
}

async fn stop_before_receipt(
    shared: &Arc<SharedData>,
    first: &Fixture,
    owner: &EffectOwner,
    id: &AttemptId,
    stop: crate::services::turn_orchestrator::native_settlement::NativeControlResult,
) -> TurnKey {
    use crate::services::turn_orchestrator::native_settlement::NativeControlKind::Stop;
    let (old, _) = b2b_active(first, shared).await;
    let snapshot = shared.mailbox(old.channel_id).snapshot().await;
    assert!(snapshot.holds_input() && owned_receipts(owner, id).await.is_empty());
    {
        let mut store = owner.lock().await;
        let fence = store.settlement().control_fence(id).unwrap();
        let request = store
            .settlement()
            .request_native_control(fence.clone(), &snapshot, Stop)
            .unwrap();
        store.commit_native_control(request).await.unwrap();
        let permit = store.claim_native_control(&fence, &snapshot).await.unwrap();
        let sent = permit
            .perform(store.settlement(), &fence, &snapshot, |_| true, |_, _| stop)
            .unwrap();
        store.commit_native_control(sent).await.unwrap();
    }
    old
}

#[tokio::test]
async fn accepted_stop_needs_idle_and_a_late_receipt_still_wins_once_pg() {
    use crate::services::turn_orchestrator::native_settlement::NativeControlResult::{
        InterruptAccepted, Unconfirmed,
    };
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for (stop, late) in [
        (InterruptAccepted, false),
        (InterruptAccepted, true),
        (Unconfirmed, false),
    ] {
        let channel = crate::test_support::synthetic_channel_id();
        let (shared, f, id, owner) = codex_primary(&pool, &root, channel).await;
        let turn = stop_before_receipt(&shared, &f, &owner, &id, stop).await;
        let mut capture = SupplyCapture::new(&f, &root.join(format!("writer-{channel}")), true);
        native_poll(&mut capture, &shared).await;
        assert!(receipts(&pool, turn).await.is_empty());
        if late {
            codex_rollout(&f);
        } else {
            let source = f.ticket.source.as_ref().unwrap();
            let mut file = File::options()
                .append(true)
                .open(&source.transcript)
                .unwrap();
            start_codex_turn(&mut file, &source.session_id, "one");
            writeln!(file, "{}", codex_event("turn_aborted", "one")).unwrap();
        }
        native_poll(&mut capture, &shared).await;
        native_poll(&mut capture, &shared).await;
        let current = shared.mailbox(turn.channel_id).snapshot().await;
        let saved = receipts(&pool, turn).await;
        if stop == Unconfirmed {
            assert!(current.holds_input() && saved.is_empty());
        } else {
            assert!(!current.holds_input() && current.cancel_token.is_none());
            assert_eq!(saved.len(), 1);
            assert_eq!(
                saved[0].1.as_deref(),
                Some(if late { "completed" } else { "cancelled" })
            );
        }
        drop(owner);
        stop_shared(shared).await;
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn stopping_before_a_receipt_releases_the_thread_for_parent_node_selection_pg() {
    use crate::services::discord::{
        commands::node::movement::verify_family, shared_state::IdleClear,
    };
    use crate::services::turn_orchestrator::native_settlement::NativeControlResult::{
        InterruptAccepted, Unconfirmed,
    };
    use ProviderKind::{Claude, Codex};

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let http = Arc::new(poise::serenity_prelude::Http::new(""));
    for (provider, restart, stop) in [
        (Claude, false, InterruptAccepted),
        (Claude, true, InterruptAccepted),
        (Codex, false, InterruptAccepted),
        (Codex, true, InterruptAccepted),
        (Codex, false, Unconfirmed),
    ] {
        let parent = crate::test_support::synthetic_channel_id();
        let channel = crate::test_support::synthetic_channel_id();
        let shared = receipt_boot(&pool, &root, provider.clone(), 1, channel).await;
        let (first, id, owner) = registered_primary(&shared, &root, channel, "stopped").await;
        let old = stop_before_receipt(&shared, &first, &owner, &id, stop).await;
        drop(owner);
        let shared = if restart {
            stop_shared(shared).await;
            receipt_boot(&pool, &root, provider.clone(), 2, channel).await
        } else {
            shared
        };
        let owner = active_owner(&shared, channel).await;
        let source = first.ticket.source.as_ref().unwrap();
        let text = "next question";
        let (next, key) = reserve_receipt(&shared, channel, channel + 2, source, text, true).await;
        let fixture = receipt_fixture(&owner, &next, &root.join("next.json")).await;
        let (turn, _) = b2b_active(&fixture, &shared).await;
        r3_keyed(&shared, channel, &next, &key).await;
        let mut capture =
            SupplyCapture::new(&fixture, &root.join(format!("writer-{channel}")), true);
        native_poll(&mut capture, &shared).await;
        assert!(receipts(&pool, old).await.is_empty());
        write_answer(
            &shared,
            channel,
            &source.session_id,
            &source.transcript,
            text,
            "reply",
        );
        native_poll(&mut capture, &shared).await;
        native_poll(&mut capture, &shared).await;
        retired(&owner, &next, ResultKind::Executed).await;
        assert_eq!(receipts(&pool, turn).await.len(), 1);
        let current = shared.mailbox(old.channel_id).snapshot().await;
        assert!(
            !current.holds_input(),
            "{provider:?} restart={restart} stop={stop:?}"
        );
        let local = crate::db::dispatched_sessions::hosted_execution::test_support::owner(
            &channel.to_string(),
        );
        verify_family(
            IdleClear(&http, &shared),
            &[parent, channel],
            &local.owner_node,
        )
        .await
        .unwrap();
        assert_eq!(
            receipts(&pool, old).await,
            [(vec!["stopped".to_owned()], Some("cancelled".into()))]
        );
        drop(owner);
        stop_shared(shared).await;
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn codex_answers_reply_to_their_inputs_through_the_running_writer_pg() {
    use super::terminal::serve_writer;

    fn append(path: &Path, rows: impl IntoIterator<Item = Value>) {
        let mut file = File::options().append(true).open(path).unwrap();
        let rows: String = rows.into_iter().map(|row| format!("{row}\n")).collect();
        file.write_all(rows.as_bytes()).unwrap();
    }

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let base = 940_000_000_010_907;
    let (shared, ..) = codex_primary(&pool, &root, base).await;
    let mut seen = Vec::new();
    let mut expected = Vec::new();
    for (step, case) in ["continued", "fresh", "thread"].into_iter().enumerate() {
        let channel = base + 100 * (step as u64 + 1);
        crate::services::discord::host_defer_gate::tests::map_channel(
            &shared,
            ChannelId::new(channel),
            "codex",
        )
        .await;
        if case == "thread" {
            crate::services::channel_roles::config_projection::remember_thread_parent(
                ChannelId::new(channel),
                ChannelId::new(base),
            );
        }
        let path = root.join(format!("runtime/reply-{channel}.jsonl"));
        File::create(&path).unwrap();
        let mut opener = format!("[User: tester (ID: 7)] {case} input");
        if case == "continued" {
            append(
                &path,
                [json!({"type":"session_meta","payload":{"id":"native","source":"cli"}})],
            );
            append(&path, [codex_event("task_started", "prior")]);
            append(&path, codex_input("prior", "earlier input"));
            append(
                &path,
                codex_reply("prior", "earlier answer", "final_answer"),
            );
            append(&path, [codex_event("task_complete", "prior")]);
        } else {
            opener = format!("[직전 세션 provider=codex session_id=old path=\"/old\"]\n\n{opener}");
        }
        let metadata = path.metadata().unwrap();
        let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(&metadata);
        let mut source = crate::domain::human_input::native_source::Source {
            target: receipt_target(&shared, &root, channel).await,
            provider: "codex".into(),
            session_id: "native".into(),
            transcript: path.clone(),
            file: [dev, ino],
            offset: metadata.len(),
            binding_watermark: None,
        };
        let (id, key) =
            reserve_receipt(&shared, channel, channel + 1, &source, &opener, true).await;
        r3_keyed(&shared, channel, &id, &key).await;
        let owner = active_owner(&shared, channel).await;
        let f = receipt_fixture(&owner, &id, &path.with_extension("json")).await;
        b2b_active(&f, &shared).await;
        let capture = SupplyCapture::new(&f, &root.join(format!("writer-{channel}")), true);
        let posts = capture.posts.clone();
        let finish_writer = serve_writer(
            channel,
            &shared,
            ShadowProvider::Codex,
            capture.writer,
            capture.bindings,
        );
        let posted = async |text: &str| {
            poll_within(
                async || {
                    let sent = posts.replies(channel);
                    (sent.iter().any(|(body, _)| body.contains(text)))
                        .then_some(())
                        .ok_or_else(|| format!("{case}: {sent:?}"))
                },
                WAIT_CAP,
                "the Codex answer is posted",
            )
            .await
            .unwrap();
        };
        if case == "continued" {
            posted("earlier answer").await;
            expected.push((case, "earlier answer", None));
        } else {
            append(
                &path,
                [json!({"type":"session_meta","payload":{"id":"native","source":"cli"}})],
            );
        }
        append(
            &path,
            [
                codex_event("task_started", "one"),
                json!({"type":"turn_context","payload":{"turn_id":"one","model":"gpt-native"}}),
            ],
        );
        if case != "continued" {
            let [context, _] = codex_input(
                "one",
                "# AGENTS.md instructions for /work\n\n<INSTRUCTIONS>\nrules\n</INSTRUCTIONS>",
            );
            append(&path, [context]);
        }
        append(&path, codex_input("one", &opener));
        append(&path, codex_reply("one", "first answer", "commentary"));
        posted("first answer").await;
        expected.push((case, "first answer", Some(channel + 1)));
        source.offset = path.metadata().unwrap().len();
        let steer = "[User: tester (ID: 7)] steered input";
        let (id, key) = reserve_receipt(&shared, channel, channel + 2, &source, steer, false).await;
        r3_keyed(&shared, channel, &id, &key).await;
        append(&path, codex_input("one", steer));
        append(&path, codex_reply("one", "steered answer", "final_answer"));
        append(&path, [codex_event("task_complete", "one")]);
        posted("steered answer").await;
        expected.push((case, "steered answer", Some(channel + 2)));
        finish_writer().await;
        for (_, text, _) in expected.iter().filter(|(of, ..)| *of == case) {
            for (body, reply) in posts.replies(channel) {
                if body.contains(text) {
                    seen.push((case, *text, reply));
                }
            }
        }
    }
    pool.close().await;
    db.drop().await;
    assert_eq!(seen, expected);
}

#[tokio::test]
async fn a_growing_codex_turn_is_announced_at_most_once_a_second_pg() {
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use sqlx::postgres::PgListener;

    async fn op(listener: &mut PgListener) -> Value {
        loop {
            let notice = await_within(listener.recv(), WAIT_CAP).await.unwrap();
            let notice: Value = serde_json::from_str(notice.payload()).unwrap();
            if notice["topic"] == "turn" {
                return notice["op"].clone();
            }
        }
    }

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 940_000_000_010_165;
    let (shared, f, _, _owner) = codex_primary(&pool, &root, channel).await;
    b2b_active(&f, &shared).await;
    codex_rollout(&f);
    let path = &f.ticket.source.as_ref().unwrap().transcript;
    let closed = std::fs::read_to_string(path).unwrap();
    let open = closed.trim_end().rfind('\n').unwrap() + 1;
    let mut rollout = File::options().append(true).open(path).unwrap();
    rollout.set_len(open as u64).unwrap();
    let mut listener = PgListener::connect_with(&pool).await.unwrap();
    listener.listen("adk_dashboard").await.unwrap();
    let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
    let began = std::time::Instant::now();
    native_poll(&mut capture, &shared).await;
    assert_eq!(op(&mut listener).await, "created");
    for text in ["more", "still more"] {
        let row = json!({"type":"response_item","payload":{"type":"message","role":"assistant",
            "content":[{"type":"output_text","text":text}]}});
        writeln!(rollout, "{row}").unwrap();
        native_poll(&mut capture, &shared).await;
    }
    assert_eq!(op(&mut listener).await, "updated");
    assert!(began.elapsed() >= Duration::from_secs(1));
    let turns = live(&shared, channel).await;
    let events = turns[0]["events"].as_array().unwrap().iter();
    let said: Vec<_> = events.filter(|e| e["kind"] == "assistant").collect();
    let said: Vec<_> = said.iter().map(|e| e["content"].clone()).collect();
    assert_eq!(said, ["codex answer", "more", "still more"]);
    drop(listener);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn codex_rollout_completes_and_marks_the_original_input_pg() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 940_000_000_008_705;
    let (shared, f, _id, owner) = codex_primary(&pool, &root, channel).await;
    shared
        .turn_view_reconciler
        .record_test_reactions(Arc::new(poise::serenity_prelude::Http::new("")));
    let (turn, _actor) = b2b_active(&f, &shared).await;
    codex_rollout(&f);
    let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
    native_poll(&mut capture, &shared).await;
    reactions_drained(&owner).await;
    let saved = receipts(&pool, turn).await;
    let completed = shared
        .turn_view_reconciler
        .ops()
        .into_iter()
        .filter(|op| op.add && op.emoji == '✅')
        .map(|op| (op.target.channel_id.get(), op.target.message_id.get()))
        .collect::<Vec<_>>();
    pool.close().await;
    db.drop().await;
    assert_eq!(
        completed,
        [(channel, channel + 1)],
        "terminal receipts {saved:?}"
    );
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].1.as_deref(), Some("completed"));
    assert!(
        saved[0]
            .0
            .contains(&crate::db::turns::discord_delivery_origin(
                channel,
                channel + 1
            ))
    );
}

#[tokio::test]
async fn a_codex_exit_whose_row_the_next_input_replaced_posts_one_notice_pg() {
    for received in [false, true] {
        codex_exit_after_replacement(received).await;
    }
}

async fn codex_exit_after_replacement(received: bool) {
    use super::terminal::{hosted_row, install_next_execution, serve_writer};
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedCasOutcome, HostedRecord, retire_pg,
    };

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 940_000_000_007_681;
    let (shared, f, id, owner) = codex_primary(&pool, &root, channel).await;
    let source = f.ticket.source.as_ref().unwrap();
    let mut rollout = File::create(&source.transcript).unwrap();
    if received {
        codex_prompt(&mut rollout, &source.session_id, 1_796_439_600_250);
    } else {
        let meta = json!({"type":"session_meta","payload":{"id":source.session_id}});
        writeln!(rollout, "{meta}").unwrap();
    }
    let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
    native_poll(&mut capture, &shared).await;
    let finish_writer = serve_writer(
        channel,
        &shared,
        ShadowProvider::Codex,
        capture.writer,
        capture.bindings,
    );
    let notices = async || -> Vec<String> {
        sqlx::query_scalar("SELECT content FROM message_outbox WHERE target=$1 ORDER BY id")
            .bind(format!("channel:{channel}"))
            .fetch_all(&pool)
            .await
            .unwrap()
    };
    crate::services::tui_o::writer::host::drained(channel, WAIT_CAP)
        .await
        .unwrap();
    assert!(notices().await.is_empty(), "a live provider ends no turn");

    let row = hosted_row(&shared, &pool, channel).await;
    let HostedRecord::Known(ended) = &row.record else {
        panic!("{row:?}")
    };
    assert_eq!(
        retire_pg(&pool, &row, &ended.owner, &ended.execution_nonce).await,
        Ok(HostedCasOutcome::Written)
    );
    install_next_execution(&shared, &pool, channel).await;
    let mut next = f.ticket.source.clone().unwrap();
    next.target["execution_nonce"] = "next-execution".into();
    super::native_redesign_red::r3_reserve_at(
        &shared,
        channel,
        (channel + 2, "next input", None),
        "next",
        &next,
        false,
        true,
    )
    .await;
    super::terminal::settled_by_its_writer(&owner, &id).await;
    finish_writer().await;
    let notices = notices().await;
    assert_eq!(notices.len(), usize::from(received), "{notices:?}");
    if received {
        assert!(notices[0].contains("공급자 프로세스가 종료되어"));
    }
    retired(&owner, &id, ResultKind::Cancelled).await;
    pool.close().await;
    db.drop().await;
}

fn hourglass_and_stop(shared: &SharedData, channel: u64, message: u64) -> [Option<bool>; 2] {
    let ops = shared.turn_view_reconciler.ops();
    ['⏳', '🛑'].map(|emoji| {
        ops.iter()
            .filter(|op| {
                op.target.channel_id.get() == channel
                    && op.target.message_id.get() == message
                    && op.emoji == emoji
            })
            .next_back()
            .map(|op| op.add)
    })
}

pub(super) async fn note_accepted(shared: &SharedData, channel: u64, message: u64) {
    let target =
        crate::services::discord::turn_view_reconciler::TurnViewTarget::intake_user_message(
            ChannelId::new(channel),
            poise::serenity_prelude::MessageId::new(message),
        );
    assert!(
        shared
            .turn_view_reconciler
            .note_early_for_tests(shared, target)
            .await
    );
}

pub(super) async fn shows_stopped(shared: &SharedData, channel: u64, message: u64) {
    poll_within(
        async || {
            let marks = hourglass_and_stop(shared, channel, message);
            (marks == [Some(false), Some(true)])
                .then_some(())
                .ok_or_else(|| format!("message {message} hourglass and stop marks: {marks:?}"))
        },
        WAIT_CAP,
        "an interrupted input swaps its hourglass for the stop mark",
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn an_interrupted_claude_turn_marks_every_original_stopped_pg() {
    use super::native_redesign_red::r3_reserve_merged;
    use crate::services::discord::turn_stop::codex_stop_delivery::{
        HostedStop, hosted_command_stop,
    };

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut shared = r3_boot(&root, &authority, &pool, 1);
    let http = Arc::new(poise::serenity_prelude::Http::new(""));
    shared
        .turn_view_reconciler
        .record_test_reactions(http.clone());

    for (channel, restarted) in [(940_000_000_007_651, false), (940_000_000_007_661, true)] {
        let originals = [channel + 1, channel + 2];
        let path = root.join(format!("runtime/stopped-{channel}.json"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let transcript = path.with_extension("jsonl");
        let mut rows = File::create(&transcript).unwrap();
        let (dev, ino) =
            crate::services::tui_o::shadow::capture::file_identity(&transcript.metadata().unwrap());
        let source = crate::domain::human_input::native_source::Source {
            target: receipt_target(&shared, &root, channel).await,
            provider: "claude".into(),
            session_id: "native".into(),
            transcript,
            file: [dev, ino],
            offset: 0,
            binding_watermark: None,
        };
        let context = Some(b2b_context(channel, originals[0]).stored());
        let (id, key) = r3_reserve_merged(
            &shared,
            channel,
            (&originals, FRAME, context),
            &format!("stopped-{channel}"),
            &source,
            true,
            true,
        )
        .await;
        let owners = shared.restart.native_channel_owners.get().unwrap();
        owners.bind_source(channel, &id, source, 1).await.unwrap();
        r3_keyed(&shared, channel, &id, &key).await;
        let owner = owners.channel(channel).await.unwrap();
        let ticket = owner.lock().await.native_ticket(&id).unwrap();
        drop(owner);
        let f = Fixture {
            history: crate::services::tui_input::human_frame::history::v2::Registry::at(path),
            ticket,
            input: Value::Null,
        };
        for message in originals {
            note_accepted(&shared, channel, message).await;
        }
        let (turn, token) = b2b_active(&f, &shared).await;
        writeln!(rows, "{}", user("own", FRAME)).unwrap();
        writeln!(rows, "{}", answer("partial", "a partial answer")).unwrap();
        let mut capture = SupplyCapture::new(&f, &root.join(format!("writer-{channel}")), true);
        native_poll(&mut capture, &shared).await;

        let refused = hosted_command_stop(
            &shared,
            &ProviderKind::Claude,
            turn.channel_id,
            &token,
            "!stop",
        )
        .await;
        assert!(
            matches!(refused, Some(HostedStop::Refused(_))),
            "{refused:?}"
        );
        for message in originals {
            assert_eq!(
                hourglass_and_stop(&shared, channel, message),
                [Some(true), None],
                "an unconfirmed stop keeps the hourglass"
            );
        }

        if restarted {
            drop(capture);
            drop(token);
            stop_shared(shared).await;
            shared = r3_boot(&root, &authority, &pool, 2);
            shared
                .turn_view_reconciler
                .record_test_reactions(http.clone());
            capture = SupplyCapture::new(&f, &root.join(format!("writer-{channel}-2")), true);
        }
        let interrupt = user("interrupt", "[Request interrupted by user]");
        writeln!(rows, "{interrupt}").unwrap();
        native_poll(&mut capture, &shared).await;
        for message in originals {
            shows_stopped(&shared, channel, message).await;
        }
        let owner = active_owner(&shared, channel).await;
        retired(&owner, &id, ResultKind::Cancelled).await;
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn an_interrupted_codex_turn_marks_its_original_stopped_pg() {
    use crate::services::discord::turn_view_reconciler::TurnViewDelivery;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 940_000_000_007_671;
    let (shared, f, id, owner) = codex_primary(&pool, &root, channel).await;
    shared
        .turn_view_reconciler
        .record_test_reactions(Arc::new(poise::serenity_prelude::Http::new("")));
    note_accepted(&shared, channel, channel + 1).await;
    let (_turn, _actor) = b2b_active(&f, &shared).await;
    codex_rollout(&f);
    let transcript = &f.ticket.source.as_ref().unwrap().transcript;
    let complete = std::fs::read_to_string(transcript).unwrap();
    std::fs::write(
        transcript,
        complete.replace(r#""type":"task_complete""#, r#""type":"turn_aborted""#),
    )
    .unwrap();
    let capture = SupplyCapture::new(&f, &root.join("writer"), true);
    shared
        .turn_view_reconciler
        .queue_test_deliveries(vec![TurnViewDelivery::Delivered, TurnViewDelivery::Failed]);
    let finish_writer = super::terminal::serve_writer(
        channel,
        &shared,
        ShadowProvider::Codex,
        capture.writer,
        capture.bindings,
    );
    shows_stopped(&shared, channel, channel + 1).await;
    reactions_drained(&owner).await;
    retired(&owner, &id, ResultKind::Cancelled).await;
    finish_writer().await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn codex_native_completion_saves_the_answer_and_session_pg() {
    use crate::services::discord::turn_finalizer::native_effects::{
        NativeEffectPorts, capture_evidence,
    };
    use crate::services::tui_o::writer::input_facts::native::Projection;
    use crate::services::turn_orchestrator::native_settlement::{Receipt, ReceiptKind};
    use sha2::{Digest, Sha256};

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 940_000_000_008_715;
    let shared = codex_shared(&pool, &root, channel).await;
    let target = receipt_target(&shared, &root, channel).await;
    use crate::db::dispatched_sessions::rotation_selector::{
        SelectorClear, capture_selector_pg, clear_selector_pg,
    };
    let (row_id, key): (i64, String) =
        sqlx::query_as("SELECT id,session_key FROM sessions WHERE channel_id=$1")
            .bind(channel.to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
    let mut run = b2b_context(channel, channel + 1);
    run.provider = ProviderKind::Codex;
    run.input_origin_ids = vec!["dlg:8705:codex".into()];
    run.session_key = Some(key);
    let snapshot = capture_selector_pg(
        &pool,
        row_id,
        "codex",
        &shared.token_hash,
        &channel.to_string(),
        Some(("incarnation-1", None)),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        clear_selector_pg(&pool, &snapshot, uuid::Uuid::new_v4())
            .await
            .unwrap(),
        SelectorClear::Cleared
    );
    let (f, id, owner) = effect_fixture_with_context(
        &shared,
        &root.join("runtime/registered.json"),
        channel,
        run.user_msg_id,
        true,
        target,
        Some(run.stored()),
    )
    .await;
    let (turn, _actor) = b2b_active(&f, &shared).await;
    let (row, end) = codex_rollout_at(&f, chrono::Utc::now().timestamp_millis() + 1);
    let source = f.ticket.source.as_ref().unwrap();
    let bytes = std::fs::read(&source.transcript).unwrap();
    let through = bytes.len() as u64;
    let binding = SourceBinding {
        channel_id: channel,
        provider: ShadowProvider::Codex,
        source: SourceId {
            session_id: source.session_id.clone(),
            path: source.transcript.clone(),
            dev: source.file[0],
            ino: source.file[1],
        },
    };
    let (_, projection) =
        Projection::reopen(binding, through, &hex::encode(Sha256::digest(&bytes))).unwrap();
    let turn_id = crate::db::turns::discord_turn_id(channel, channel + 1);
    let revision = crate::db::session_transcripts::capture_native_transcript_revision(
        &pool,
        &turn_id,
        &channel.to_string(),
    )
    .await
    .unwrap();
    {
        let mut state = owner.lock().await;
        let bound = state
            .settlement()
            .attempt(&id)
            .unwrap()
            .phase
            .source()
            .unwrap();
        let receipt = Receipt {
            source: bound.source.clone(),
            generation: bound.generation,
            kind: ReceiptKind::User,
            row,
            end,
        };
        let marker = format!(
            "{row}:{:x}",
            Sha256::digest(&bytes[row as usize..end as usize])
        );
        let frame = hex::encode(Sha256::digest(FRAME.as_bytes()));
        state
            .record_exact_receipt(&id, &f.ticket, receipt, &marker, &frame, through)
            .await
            .unwrap();
        let evidence = projection
            .unwrap()
            .analyze(&state.native_evidence_registrations())
            .unwrap()
            .evidence
            .pop()
            .expect("completed Codex rollout");
        let (command, capture) = capture_evidence(
            state.settlement().attempt(&id).unwrap(),
            &id,
            &evidence,
            Some(revision),
            true,
        )
        .unwrap();
        state
            .publish_effect(id.clone(), command, capture)
            .await
            .unwrap();
    }
    NativeEffectPorts::new(&shared)
        .drive(&owner, &id)
        .await
        .unwrap();
    let saved = receipts(&pool, turn).await;
    assert_eq!(tokens(&pool, turn).await, [7, 0, 13, 42]);
    let answers = sqlx::query_as::<_, (String, Value, Value)>(
        "SELECT assistant_message, events_json->0, jsonb_path_query_array(events_json, '$[*].model') FROM session_transcripts WHERE turn_id = $1 AND channel_context",
    )
    .bind(turn_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    let selector = shared
        .core
        .lock()
        .await
        .sessions
        .get(&ChannelId::new(channel))
        .and_then(|live| live.session_id.clone());
    pool.close().await;
    db.drop().await;
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].1.as_deref(), Some("completed"));
    let span = json!({"kind":"task","tool_name":"CommandExecution","is_error":false,
        "span_id":"command","offset_ms":100,"exec_ms":250});
    assert_eq!(
        (answers, selector),
        (
            vec![("codex answer".to_owned(), span, json!(["gpt-native"]))],
            Some(source.session_id.clone())
        )
    );
}

#[tokio::test]
async fn native_completion_after_restart_records_owned_metadata_once_pg() {
    records_owned_metadata_once_after_restart(&[
        (
            940_000_000_010_968,
            ProviderKind::Claude,
            [7, 11, 13, 42],
            false,
        ),
        (
            941_000_000_010_968,
            ProviderKind::Codex,
            [7, 0, 13, 42],
            false,
        ),
    ])
    .await;
}

#[tokio::test]
async fn native_completion_captured_before_the_deploy_keeps_its_metadata_pg() {
    records_owned_metadata_once_after_restart(&[(
        942_000_000_010_968,
        ProviderKind::Claude,
        [7, 11, 13, 42],
        true,
    )])
    .await;
}

async fn records_owned_metadata_once_after_restart(cases: &[(u64, ProviderKind, [i64; 4], bool)]) {
    use crate::services::discord::runtime_store::durable_probe::{Plan, Step, Watch};
    use crate::services::discord::turn_finalizer::native_effects::{
        NativeEffectPorts, capture_evidence,
    };
    use crate::services::observability::events::test_capture::capture_async;
    use crate::services::tui_o::writer::input_facts::native::Projection;
    use crate::services::turn_orchestrator::native_settlement::{Receipt, ReceiptKind};
    use sha2::{Digest, Sha256};

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let started = "2026-12-05T03:00:00.000Z";
    let closed = "2026-12-05T03:00:04.000Z";
    let finished = chrono::DateTime::parse_from_rfc3339(closed)
        .unwrap()
        .with_timezone(&chrono::Utc);

    let config_guard = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    for (channel, provider, expected_tokens, before_deploy) in cases.iter().cloned() {
        let thread = provider == ProviderKind::Codex;
        let bound_channel = if thread { channel + 3 } else { channel };
        let bound = format!("bound-{}", provider.as_str());
        let mut config = crate::config::Config::default();
        config.agents = serde_json::from_value(json!([{
            "id": bound, "name": "Bound", "provider": provider.as_str(),
            "channels": {(provider.as_str()): {"id": bound_channel.to_string()}}
        }]))
        .unwrap();
        crate::config_live_reload::install(config);
        sqlx::query("INSERT INTO agents (id, name) VALUES ($1, $1)")
            .bind(&bound)
            .execute(&pool)
            .await
            .unwrap();
        if thread {
            crate::services::channel_roles::config_projection::remember_thread_parent(
                ChannelId::new(channel),
                ChannelId::new(bound_channel),
            );
        }
        let live = receipt_boot(&pool, &root, provider.clone(), 1, channel).await;
        let agent = format!("metadata-{}", provider.as_str());
        sqlx::query("INSERT INTO agents (id, name) VALUES ($1, $1)")
            .bind(&agent)
            .execute(&pool)
            .await
            .unwrap();
        let target = receipt_target(&live, &root, channel).await;
        let key: String = sqlx::query_scalar("UPDATE sessions SET agent_id=$1 WHERE provider=$2 AND discord_token_hash=$3 AND channel_id=$4 RETURNING session_key")
            .bind(&agent).bind(provider.as_str()).bind(&live.token_hash).bind(channel.to_string())
            .fetch_one(&pool).await.unwrap();
        let ended = provider == ProviderKind::Codex;
        let mut run = b2b_context(channel, channel + 1);
        run.session_key = Some(key.clone());
        run.provider = provider.clone();
        run.agent_id = crate::services::discord::turn_finalizer::terminal_handler::native_supply::native_completion::turn_role(
            Some(&pool),
            ChannelId::new(channel),
            None,
            Some(&key),
        )
        .await
        .agent_id;
        run.started_at = started.into();
        run.logical_channel_id = Some(channel + 2);
        run.thread_id = Some(channel);
        let mut execution = run.stored();
        if before_deploy {
            execution.as_object_mut().unwrap().remove("agent_id");
        }
        let (f, id, owner) = effect_fixture_with_context(
            &live,
            &root.join(format!("runtime/metadata-{channel}.json")),
            channel,
            run.user_msg_id,
            true,
            target,
            Some(execution),
        )
        .await;
        let (turn, actor) = b2b_active(&f, &live).await;
        let source = f.ticket.source.as_ref().unwrap();
        let (row, end, shadow_provider) = if provider == ProviderKind::Codex {
            let (row, end) = codex_rollout(&f);
            let text = std::fs::read_to_string(&source.transcript).unwrap();
            let mut rows: Vec<Value> = text
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            rows.last_mut().unwrap()["timestamp"] = json!(closed);
            std::fs::write(
                &source.transcript,
                rows.iter()
                    .map(|line| format!("{line}\n"))
                    .collect::<String>(),
            )
            .unwrap();
            (row, end, ShadowProvider::Codex)
        } else {
            let mut transcript = File::create(&source.transcript).unwrap();
            let mut prompt = user("own", FRAME);
            prompt["timestamp"] = json!(started);
            writeln!(transcript, "{prompt}").unwrap();
            let end = transcript.metadata().unwrap().len();
            let mut reply = answer("answer", "the native answer");
            reply["timestamp"] = json!(closed);
            reply["message"]["usage"] = json!({"input_tokens":7, "cache_creation_input_tokens":11,
                "cache_read_input_tokens":13, "output_tokens":42});
            writeln!(transcript, "{reply}").unwrap();
            let mut close: Value = serde_json::from_str(CLOSE).unwrap();
            close["timestamp"] = json!(closed);
            close["sessionId"] = json!(source.session_id);
            writeln!(transcript, "{close}").unwrap();
            (0, end, ShadowProvider::Claude)
        };
        let bytes = std::fs::read(&source.transcript).unwrap();
        let through = bytes.len() as u64;
        let binding = SourceBinding {
            channel_id: channel,
            provider: shadow_provider,
            source: SourceId {
                session_id: source.session_id.clone(),
                path: source.transcript.clone(),
                dev: source.file[0],
                ino: source.file[1],
            },
        };
        let (_, projection) =
            Projection::reopen(binding, through, &hex::encode(Sha256::digest(&bytes))).unwrap();
        let turn_id = crate::db::turns::discord_turn_id(channel, channel + 1);
        let revision = crate::db::session_transcripts::capture_native_transcript_revision(
            &pool,
            &turn_id,
            &channel.to_string(),
        )
        .await
        .unwrap();
        {
            let mut state = owner.lock().await;
            let bound = state
                .settlement()
                .attempt(&id)
                .unwrap()
                .phase
                .source()
                .unwrap();
            let receipt = Receipt {
                source: bound.source.clone(),
                generation: bound.generation,
                kind: ReceiptKind::User,
                row,
                end,
            };
            let marker = if provider == ProviderKind::Codex {
                format!(
                    "{row}:{:x}",
                    Sha256::digest(&bytes[row as usize..end as usize])
                )
            } else {
                "own".to_owned()
            };
            let frame = hex::encode(Sha256::digest(FRAME.as_bytes()));
            state
                .record_exact_receipt(&id, &f.ticket, receipt, &marker, &frame, through)
                .await
                .unwrap();
            let evidence = projection
                .unwrap()
                .analyze(&state.native_evidence_registrations())
                .unwrap()
                .evidence
                .pop()
                .expect("completed native rollout");
            let (command, mut capture) = capture_evidence(
                state.settlement().attempt(&id).unwrap(),
                &id,
                &evidence,
                Some(revision),
                true,
            )
            .unwrap();
            if before_deploy {
                let proof = capture.proof.as_mut().unwrap().as_object_mut().unwrap();
                assert!(proof.remove("source_digest").is_some());
            }
            state
                .publish_effect(id.clone(), command, capture)
                .await
                .unwrap();
        }
        drop(owner);
        drop(actor);
        stop_shared(live).await;
        let shared = receipt_boot(&pool, &root, provider.clone(), 2, channel).await;
        assert!(shared.mailbox_peek(ChannelId::new(channel)).is_none());
        let successor = format!("{agent}-successor");
        sqlx::query("INSERT INTO agents (id, name) VALUES ($1, $1)")
            .bind(&successor)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE sessions SET agent_id=$1 WHERE session_key=$2")
            .bind(&successor)
            .bind(&key)
            .execute(&pool)
            .await
            .unwrap();
        let owner = active_owner(&shared, channel).await;
        owner.lock().await.claim_effect(&id).await.unwrap().unwrap();
        let snapshot = root
            .join("runtime/native-settlement")
            .join(id.namespace.replace('/', "~"))
            .join(format!("{channel}.json"));
        let ((), mut events) = capture_async(async {
            let failed_ack = Watch::new(
                &snapshot,
                Plan {
                    fail: vec![Step::CreateTemp],
                    ..Default::default()
                },
            );
            let port = NativeEffectPorts::new(&shared);
            assert!(port.drive_execution(&owner, &id, ended).await.is_err());
            assert_eq!(failed_ack.count(Step::CreateTemp), 1);
        })
        .await;
        drop(owner);
        stop_shared(shared).await;
        let shared = receipt_boot(&pool, &root, provider.clone(), 3, channel).await;
        let owner = active_owner(&shared, channel).await;
        let ((), replay_events) = capture_async(async {
            let port = NativeEffectPorts::new(&shared);
            assert!(port.drive_execution(&owner, &id, ended).await.unwrap());
            assert!(port.drive_execution(&owner, &id, ended).await.unwrap());
        })
        .await;
        events.extend(replay_events);
        if ended {
            let core = shared.core.lock().await;
            let session = core.sessions.get(&ChannelId::new(channel)).unwrap();
            assert!(session.session_id.is_none());
            assert!(session.history.is_empty());
        }
        retired(&owner, &id, ResultKind::Executed).await;
        assert!(
            matches!(
                receipts(&pool, turn).await.as_slice(),
                [(_, Some(outcome))] if outcome == "completed"
            ),
            "{provider:?}"
        );
        assert_eq!(tokens(&pool, turn).await, expected_tokens, "{provider:?}");
        let metadata = poll_within(async || {
            let row = sqlx::query_as::<_, (Option<String>, Option<i64>, chrono::DateTime<chrono::Utc>, Option<String>)>(
                "SELECT agent_id, duration_ms, finished_at, thread_id FROM turns WHERE turn_id=$1"
            ).bind(&turn_id).fetch_one(&pool).await.map_err(|e| e.to_string())?;
            if row.0.is_none() || row.1.is_none() {
                return Err("native metadata not recorded".to_owned());
            }
            Ok(row)
        }, WAIT_CAP, "restarted native metadata").await.unwrap();
        assert_eq!(
            metadata,
            (
                Some(if thread { agent } else { bound }),
                Some(4000),
                finished,
                Some(channel.to_string())
            ),
            "{provider:?}"
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event.channel_id == Some(channel)
                    && event.event_type == "turn_finished")
                .count(),
            1,
            "{provider:?}"
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event.channel_id == Some(channel)
                    && event.event_type == "agent_quality_event"
                    && event.payload["quality_event_type"] == "turn_complete")
                .count(),
            1,
            "{provider:?}"
        );
        let metric_count = std::fs::read_dir(root.join("metrics"))
            .unwrap()
            .filter_map(Result::ok)
            .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
            .flat_map(|text| {
                text.lines()
                    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                    .collect::<Vec<_>>()
            })
            .filter(|metric| metric["channel_id"] == channel)
            .count();
        assert_eq!(metric_count, 1, "{provider:?}");
        drop(owner);
        stop_shared(shared).await;
    }
    drop(config_guard);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn restart_mid_send_replays_only_an_absent_unstarted_input_before_its_followers_pg() {
    use super::native_redesign_red::r3_authorized;
    use crate::services::discord::{
        host_teardown_gate::test_support::ResumeOwnerWakeProbe,
        router::message_handler::owner_recover, turn_finalizer::native_prepare::fixtures,
    };
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let _log = super::terminal::BindingLogRoot::enter(&root);
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut channel =
        ((chrono::Utc::now().timestamp_millis() as u64 - 1_420_070_400_000) << 22) + 9307;
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let boot = |generation| {
            let mut shared = b2b_shared(Some(pool.clone()));
            let data = Arc::get_mut(&mut shared).unwrap();
            data.provider = provider.clone();
            data.restart.current_generation = generation;
            fixtures::activate(&shared, &root);
            shared
                .turn_view_reconciler
                .record_test_reactions(Arc::new(poise::serenity_prelude::Http::new("")));
            shared
        };
        let shared = boot(1);
        let mut cases = vec![];
        for case in [
            "missing", "recorded", "queued", "started", "torn", "changed",
        ] {
            channel += 10;
            let cid = ChannelId::new(channel);
            let path = root.join(format!("{channel}.jsonl"));
            let mut file = File::create(&path).unwrap();
            let codex = provider == ProviderKind::Codex;
            if codex {
                codex_prompt(&mut file, "native", 1_796_439_600_250);
            } else {
                writeln!(file, "{}", user("working", FRAME)).unwrap();
            }
            let meta = file.metadata().unwrap();
            let target = receipt_target(&shared, Path::new("/adk/hosted.sock"), channel).await;
            let source = crate::domain::human_input::native_source::Source {
                target,
                provider: provider.as_str().into(),
                session_id: "native".into(),
                transcript: path,
                file: crate::services::tui_o::shadow::capture::file_identity(&meta).into(),
                offset: meta.len(),
                binding_watermark: None,
            };
            bound_in_log(channel, &source);
            let (id, key) =
                reserve_receipt(&shared, channel, channel + 1, &source, "first", false).await;
            r3_authorized(&shared, channel, &id, &key).await;
            shared
                .mailbox(cid)
                .v2_request(move |slot| {
                    let queue = slot.as_mut().unwrap();
                    if matches!(case, "recorded" | "started") {
                        queue.payload_started(&key, 10_001)?;
                    }
                    for (n, text) in [(2, "second"), (3, "third")] {
                        let item = serde_json::from_value(json!({
                            "author_id": 7, "message_id": channel + n, "channel_id": channel,
                            "text": text, "queued_generation": 1
                        }))
                        .unwrap();
                        assert!(queue.enqueue(&item)?);
                    }
                    Ok(())
                })
                .await
                .unwrap();
            match case {
                "recorded" => busy_rows(&mut file, codex, 2, "first"),
                "queued" if codex => writeln!(file, "{}", codex_input("one", "first")[0]).unwrap(),
                "queued" => {
                    let record = json!({"type":"queue-operation", "operation":"enqueue",
                        "sessionId":"native", "content":"first"});
                    writeln!(file, "{record}").unwrap();
                }
                "torn" => file.write_all(b"{").unwrap(),
                "changed" => {
                    let mut next = source;
                    next.session_id = "next".into();
                    next.transcript = root.join(format!("next-{channel}.jsonl"));
                    let meta = File::create(&next.transcript).unwrap().metadata().unwrap();
                    next.file =
                        crate::services::tui_o::shadow::capture::file_identity(&meta).into();
                    bound_in_log(channel, &next);
                }
                _ if codex => writeln!(file, "{}", codex_input("one", "quote: first")[0]).unwrap(),
                _ => writeln!(file, "{}", user("quote", "quote: first")).unwrap(),
            }
            cases.push((cid, case, id));
        }
        stop_shared(shared).await;
        for generation in [2, 3] {
            let shared = boot(generation);
            for (cid, case, id) in &cases {
                let mailbox = shared.mailbox(*cid);
                let (_wake, _) = ResumeOwnerWakeProbe::install(&shared, *cid, &mailbox);
                assert!(Box::pin(owner_recover(&shared, *cid)).await);
                let queued = mailbox
                    .v2_request(|slot| {
                        Ok(slot
                            .as_ref()
                            .unwrap()
                            .snapshot
                            .items
                            .iter()
                            .map(|m| m.text.clone())
                            .collect::<Vec<_>>())
                    })
                    .await
                    .unwrap();
                let expected = if *case == "missing" {
                    vec!["first", "second", "third"]
                } else {
                    vec!["second", "third"]
                };
                assert_eq!(queued, expected, "{provider:?} {case} boot {generation}");
                let posts = sqlx::query_as::<_, (String, String)>(
                    "SELECT session_key, content FROM message_outbox
                     WHERE target=$1 AND reason_code IN ('hosted.recovery_refusal', 'retained.unconfirmed')"
                ).bind(format!("channel:{}", cid.get())).fetch_all(&pool).await.unwrap();
                assert_eq!(
                    posts.len(),
                    usize::from(matches!(*case, "started" | "torn" | "changed")),
                    "{case}"
                );
                if let Some((key, text)) = posts.first() {
                    assert!(key.contains(&format!(":{}:claim-", cid.get() + 1)));
                    assert!(text.contains("다시 보내"));
                }
                if *case == "recorded" {
                    assert!(
                        !owned_receipts(&active_owner(&shared, cid.get()).await, id)
                            .await
                            .is_empty()
                    );
                }
            }
            stop_shared(shared).await;
        }
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn restart_replays_busy_inputs_after_the_greeting_once_pg() {
    for codex in [false, true] {
        switch_busy_inputs(codex, false, false).await;
    }
}

#[tokio::test]
async fn restart_recovers_a_return_committed_before_the_queue_write_pg() {
    switch_busy_inputs(false, true, false).await;
}

#[tokio::test]
async fn restart_with_a_torn_transcript_replies_once_without_replay_pg() {
    switch_busy_inputs(false, false, true).await;
}

fn busy_rows(file: &mut File, codex: bool, n: u64, body: &str) {
    if codex {
        let row = json!({"type":"response_item","payload":{"type":"message","role":"user",
            "internal_chat_message_metadata_passthrough":{"turn_id":"one"},
            "content":[{"type":"input_text","text":body}]}});
        writeln!(file, "{row}").unwrap();
        if n == 2 {
            let row = json!({"type":"response_item","payload":{"type":"reasoning","summary":[]}});
            writeln!(file, "{row}").unwrap();
        }
    } else if n == 2 {
        absorption_before_close(file, body);
    } else if n == 3 {
        let row = json!({"type":"queue-operation","operation":"enqueue","sessionId":"native",
            "content":body});
        writeln!(file, "{row}").unwrap();
        writeln!(file, "{}", answer("original-turn", "still working")).unwrap();
    }
}

pub(in crate::services::discord) async fn steered_pair(
    shared: &Arc<SharedData>,
    root: &Path,
    channel: u64,
    target: Value,
    answered: &str,
) {
    steered_group(
        shared,
        root,
        channel,
        target,
        answered,
        &["earlier", "later"],
    )
    .await;
}

pub(in crate::services::discord) async fn steered_group(
    shared: &Arc<SharedData>,
    root: &Path,
    channel: u64,
    target: Value,
    answered: &str,
    bodies: &[&str],
) {
    let receive = prepare_steered_group(shared, root, channel, target, answered, bodies).await;
    receive.await;
}

pub(in crate::services::discord) async fn prepare_steered_group(
    shared: &Arc<SharedData>,
    root: &Path,
    channel: u64,
    target: Value,
    answered: &str,
    bodies: &[&str],
) -> futures::future::BoxFuture<'static, ()> {
    let codex = shared.provider == ProviderKind::Codex;
    let path = root.join("runtime/steered.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let transcript = path.with_extension("jsonl");
    let mut file = File::create(&transcript).unwrap();
    if codex {
        codex_prompt(&mut file, "native", 1_796_439_600_250);
    } else {
        let started = answer("answer", "the native answer");
        writeln!(file, "{}\n{started}", user("own", FRAME)).unwrap();
    }
    let metadata = file.metadata().unwrap();
    let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(&metadata);
    let source = crate::domain::human_input::native_source::Source {
        target,
        provider: shared.provider.as_str().into(),
        session_id: "native".into(),
        transcript,
        file: [dev, ino],
        offset: metadata.len(),
        binding_watermark: None,
    };
    let mut joins = vec![];
    for (offset, &body) in bodies.iter().enumerate() {
        let n = offset as u64 + 2;
        let (id, key) = reserve_receipt(shared, channel, channel + n, &source, body, false).await;
        r3_keyed(shared, channel, &id, &key).await;
        busy_rows(&mut file, codex, if body == answered { 2 } else { 3 }, body);
        joins.push(id);
    }
    let shared = shared.clone();
    let writer = root.join("writer");
    Box::pin(async move {
        if codex {
            let owner = active_owner(&shared, channel).await;
            let fixture = receipt_fixture(&owner, &joins[0], &path).await;
            let mut capture = SupplyCapture::new(&fixture, &writer, true);
            native_poll(&mut capture, &shared).await;
            for id in joins {
                assert!(!owned_receipts(&owner, &id).await.is_empty());
            }
        }
    })
}

pub(in crate::services::discord) struct RunningTurn {
    owner: EffectOwner,
    id: AttemptId,
    transcript: File,
    capture: SupplyCapture,
}

impl RunningTurn {
    pub(in crate::services::discord) async fn start(
        shared: &Arc<SharedData>,
        root: &Path,
        channel: u64,
        target: Value,
    ) -> Self {
        let run = b2b_context(channel, channel + 1);
        let path = root.join("runtime/running.json");
        let context = Some(run.stored());
        let (f, id, owner) = effect_fixture_with_context(
            shared,
            &path,
            channel,
            run.user_msg_id,
            true,
            target,
            context,
        )
        .await;
        b2b_active(&f, shared).await;
        let transcript = primary_rows(&f, false);
        let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
        native_poll(&mut capture, shared).await;
        assert!(!owned_receipts(&owner, &id).await.is_empty());
        Self {
            owner,
            id,
            transcript,
            capture,
        }
    }

    pub(in crate::services::discord) async fn adopt(
        shared: &Arc<SharedData>,
        root: &Path,
        channel: u64,
    ) -> Self {
        use crate::services::tui_o::writer::binding::{BindingEvents, ChannelBindingLog};
        use sha2::{Digest, Sha256};
        let owner = active_owner(shared, channel).await;
        let (id, ticket) = poll_within(
            async || {
                let store = owner.lock().await;
                store
                    .settlement()
                    .attempts()
                    .filter(|(_, attempt)| attempt.phase.may_have_sent())
                    .filter(|(_, attempt)| attempt.phase.source().is_some())
                    .find_map(|(id, _)| Some((id.clone(), store.native_ticket(id)?)))
                    .ok_or_else(|| "no sent input holds a bound source".to_string())
            },
            WAIT_CAP,
            "the running turn's native custody",
        )
        .await
        .unwrap();
        let source = ticket.source.as_ref().unwrap();
        let transcript = File::options()
            .append(true)
            .open(&source.transcript)
            .unwrap();
        let mut capture = SupplyCapture::resume_at_scope(
            &ticket,
            &root.join("writer"),
            true,
            (0, hex::encode(Sha256::digest(b""))),
            source.file[0],
            (
                source.target["owner"].as_str().unwrap(),
                source.target["execution_nonce"].as_str().unwrap(),
            ),
            |event| {
                let log = ChannelBindingLog::new(channel, event.provider);
                log.binding_events_since(channel, 0).unwrap()
            },
        );
        native_poll(&mut capture, shared).await;
        assert!(!owned_receipts(&owner, &id).await.is_empty());
        Self {
            owner,
            id,
            transcript,
            capture,
        }
    }

    pub(in crate::services::discord) async fn cancelled(mut self, shared: &Arc<SharedData>) {
        let (owner, id, capture) = (&self.owner, &self.id, &mut self.capture);
        poll_within(
            async || {
                native_poll(capture, shared).await;
                let store = owner.lock().await;
                let phase = &store.settlement().attempt(id).unwrap().phase;
                matches!(phase, AttemptPhase::Retired { .. })
                    .then_some(())
                    .ok_or_else(|| format!("{phase:?}"))
            },
            WAIT_CAP,
            "the aborted turn retires",
        )
        .await
        .unwrap();
        retired(owner, id, ResultKind::Cancelled).await;
    }

    pub(in crate::services::discord) async fn settling(mut self, shared: &Arc<SharedData>) {
        writeln!(self.transcript, "{CLOSE}").unwrap();
        let (owner, id) = (&self.owner, &self.id);
        let committed = async {
            loop {
                let store = owner.lock().await;
                let phase = &store.settlement().attempt(id).unwrap().phase;
                if matches!(phase, AttemptPhase::OutcomeCommitted { .. }) {
                    return;
                }
                drop(store);
                tokio::task::yield_now().await;
            }
        };
        tokio::select! {
            biased;
            () = committed => {}
            () = native_poll(&mut self.capture, shared) => panic!("the turn closed at once"),
        }
    }

    pub(in crate::services::discord) async fn end(mut self, shared: &Arc<SharedData>) {
        writeln!(self.transcript, "{CLOSE}").unwrap();
        native_poll(&mut self.capture, shared).await;
        retired(&self.owner, &self.id, ResultKind::Executed).await;
    }
}

#[tokio::test]
async fn a_switch_tells_a_joined_input_only_when_its_turn_ended_without_an_answer_pg() {
    for (codex, end) in [
        (false, "answered"),
        (false, "interrupted"),
        (false, "refused"),
        (true, "answered"),
        (true, "interrupted"),
    ] {
        for received in [true, false] {
            switch_after_the_turn_ended(codex, end, received).await;
        }
    }
}

fn bound_in_log(channel: u64, source: &crate::domain::human_input::native_source::Source) {
    let logical = source.target["owner"].as_str().unwrap();
    let marker = crate::services::session_host::session_temp_path(logical, "spawn_nonce");
    std::fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(marker, source.target["execution_nonce"].as_str().unwrap()).unwrap();
    binding_events::record_verified(
        &binding_events::Proposal {
            channel_id: channel,
            provider: &source.provider,
            tmux_session: logical,
            session_id: Some(&source.session_id),
            path: source.transcript.to_str().unwrap(),
            replaced: None,
            cause: binding_events::CauseSource::Hook(binding_events::BindingCause::Startup),
            hook: None,
        },
        &SourceId {
            session_id: source.session_id.clone(),
            path: source.transcript.clone(),
            dev: source.file[0],
            ino: source.file[1],
        },
    )
    .unwrap();
}

async fn switch_after_the_turn_ended(codex: bool, end: &str, received: bool) {
    use crate::services::discord::turn_finalizer::active_supply::settle_restart;
    let answered = end == "answered";
    let case = format!("codex={codex} end={end} received={received}");
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let _log = super::terminal::BindingLogRoot::enter(&root);
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 940_000_000_017_583;
    let authority = (!codex)
        .then(|| adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap());
    let (shared, f, primary, owner) = if let Some(authority) = &authority {
        let shared = r3_boot(&root, authority, &pool, 1);
        let (f, id, owner) = registered_primary(&shared, &root, channel, "dlg:7583:ended").await;
        (shared, f, id, owner)
    } else {
        codex_primary(&pool, &root, channel).await
    };
    shared
        .turn_view_reconciler
        .record_test_reactions(Arc::new(poise::serenity_prelude::Http::new("")));
    b2b_active(&f, &shared).await;
    let mut source = f.ticket.source.clone().unwrap();
    if codex {
        let (_, prompted) = codex_rollout(&f);
        let file = File::options().write(true).open(&source.transcript);
        file.unwrap().set_len(prompted).unwrap();
    } else {
        primary_rows(&f, false);
    }
    let mut file = File::options()
        .append(true)
        .open(&source.transcript)
        .unwrap();
    source.offset = file.metadata().unwrap().len();
    bound_in_log(channel, &source);
    let joined = channel + 2;
    let (id, key) = reserve_receipt(&shared, channel, joined, &source, "earlier", false).await;
    r3_keyed(&shared, channel, &id, &key).await;
    busy_rows(&mut file, codex, 2, "earlier");
    let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
    if received {
        native_poll(&mut capture, &shared).await;
    }
    let known = owned_receipts(&owner, &id).await;
    assert_eq!(known.is_empty(), !received, "{case}");

    let last = match (codex, end) {
        (false, "answered") => serde_json::from_str(CLOSE).unwrap(),
        (false, "refused") => {
            writeln!(file, "{}", refusal("own")).unwrap();
            serde_json::from_str(CLOSE).unwrap()
        }
        (false, _) => user("interrupt", "[Request interrupted by user]"),
        (true, "answered") => {
            for row in codex_reply("one", "the joined answer", "final_answer") {
                writeln!(file, "{row}").unwrap();
            }
            codex_event("task_complete", "one")
        }
        (true, _) => codex_event("turn_aborted", "one"),
    };
    writeln!(file, "{last}").unwrap();
    let told = std::sync::Mutex::new(Vec::<u64>::new());
    let reply = |message: u64| {
        told.lock().unwrap().push(message);
        std::future::ready(Ok::<(), String>(()))
    };
    let nonce = source.target["execution_nonce"].as_str().unwrap();
    for _ in 0..2 {
        settle_restart(&shared, ChannelId::new(channel), nonce, &reply)
            .await
            .unwrap();
    }
    let expected = if answered { vec![] } else { vec![joined] };
    assert_eq!(told.into_inner().unwrap(), expected, "{case}");
    if answered {
        retired(&owner, &id, ResultKind::Executed).await;
        retired(&owner, &primary, ResultKind::Executed).await;
        let turn = TurnKey::new(ChannelId::new(channel), channel + 1, 1);
        let saved = receipts(&pool, turn).await;
        let origin = crate::db::turns::discord_delivery_origin(channel, joined);
        assert_eq!(saved.len(), 1, "{case}");
        assert!(saved[0].0.contains(&origin), "{case} {saved:?}");
        reactions_drained(&owner).await;
        let ops = shared.turn_view_reconciler.ops();
        for message in [channel + 1, joined] {
            assert!(
                ops.iter()
                    .any(|op| op.add && op.emoji == '✅' && op.target.message_id.get() == message),
                "{case} {message}"
            );
        }
    }
    pool.close().await;
    db.drop().await;
}

#[derive(Default)]
struct ReturnedMarkerGate {
    armed: std::sync::atomic::AtomicBool,
    first: std::sync::atomic::AtomicU64,
    entered: tokio::sync::Notify,
    other: tokio::sync::Notify,
    release: tokio::sync::Notify,
    calls: std::sync::Mutex<Vec<(u64, axum::http::Method, String)>>,
}

async fn gate_returned_markers(
    shared: &SharedData,
    channel: u64,
) -> (Arc<ReturnedMarkerGate>, tokio::task::JoinHandle<()>) {
    use axum::http::{Method, StatusCode, Uri};
    let gate = Arc::new(ReturnedMarkerGate::default());
    let observed = gate.clone();
    let app = axum::Router::new().fallback(move |method: Method, uri: Uri| {
        let observed = observed.clone();
        async move {
            if observed.armed.load(Ordering::SeqCst)
                && let Some((message, reaction)) =
                    [channel + 3, channel + 4].into_iter().find_map(|message| {
                        let (_, rest) = uri
                            .path()
                            .split_once(&format!("/messages/{message}/reactions/"))?;
                        Some((message, rest.split('/').next()?.to_ascii_uppercase()))
                    })
            {
                observed
                    .calls
                    .lock()
                    .unwrap()
                    .push((message, method.clone(), reaction.clone()));
                if method == Method::DELETE && reaction == "%E2%8F%B3" {
                    if observed
                        .first
                        .compare_exchange(0, message, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    {
                        observed.entered.notify_one();
                        observed.release.notified().await;
                    } else if observed.first.load(Ordering::SeqCst) != message {
                        observed.other.notify_one();
                    }
                }
            }
            StatusCode::NO_CONTENT
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    shared.turn_view_reconciler.use_test_reaction_http(Arc::new(
        poise::serenity_prelude::HttpBuilder::new("marker-fixture")
            .proxy(proxy)
            .ratelimiter_disabled(true)
            .build(),
    ));
    (gate, server)
}

async fn switch_busy_inputs(codex: bool, crash: bool, torn: bool) {
    use super::native_redesign_red::r3_reserve_at;
    use crate::services::discord::queue_io::input_owner::restart_seed::{
        Admitted, PROMPT, Seed, Target,
    };
    use crate::services::discord::runtime_store::{
        allocate_process_generation, set_process_generation_for_tests,
    };
    use crate::services::discord::turn_finalizer::active_supply::settle_restart;
    use crate::services::turn_orchestrator::{
        queued_head::v2::Fault, restart_operation::Operation,
    };
    let runtime = crate::config::TestRuntimeRootGuard::new();
    set_process_generation_for_tests(None);
    assert_ne!(allocate_process_generation(), 0);
    let root = runtime.path().canonicalize().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 940_000_000_007_583;
    let cid = ChannelId::new(channel);
    let authority = (!codex)
        .then(|| adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap());
    let (mut shared, f, _, mut owner) = if let Some(authority) = &authority {
        let shared = r3_boot(&root, authority, &pool, 1);
        let (f, id, owner) = registered_primary(&shared, &root, channel, "dlg:7583:busy").await;
        (shared, f, id, owner)
    } else {
        codex_primary(&pool, &root, channel).await
    };
    let marker_gate = if !codex && !crash && !torn {
        Some(gate_returned_markers(&shared, channel).await)
    } else {
        shared
            .turn_view_reconciler
            .record_test_reactions(Arc::new(poise::serenity_prelude::Http::new("")));
        None
    };
    let _active = b2b_active(&f, &shared).await;
    let mut source = f.ticket.source.clone().unwrap();
    if codex {
        let (_, end) = codex_rollout(&f);
        File::options()
            .write(true)
            .open(&source.transcript)
            .unwrap()
            .set_len(end)
            .unwrap();
    } else {
        primary_rows(&f, false);
    }
    let mut file = File::options()
        .append(true)
        .open(&source.transcript)
        .unwrap();
    let mut joins = vec![];
    source.offset = file.metadata().unwrap().len();
    for (n, body) in [(2, "earlier"), (3, "later"), (4, "last")] {
        let (id, key) = reserve_receipt(&shared, channel, channel + n, &source, body, false).await;
        r3_keyed(&shared, channel, &id, &key).await;
        busy_rows(&mut file, codex, n, body);
        if codex {
            joins.push(id);
        }
    }
    if codex {
        let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
        native_poll(&mut capture, &shared).await;
        for id in joins {
            assert!(!owned_receipts(&owner, &id).await.is_empty());
        }
    }
    let operation = Operation::new(
        shared.provider.as_str(),
        &shared.token_hash,
        channel,
        "move",
    )
    .unwrap();
    let mut mailbox = shared.mailbox(cid);
    let mut seed = Seed::of(&mailbox, &operation).await.unwrap();
    let nonce = source.target["execution_nonce"].as_str().unwrap();
    let target = Target {
        nonce: Some(nonce),
        dispatch: None,
    };
    assert!(matches!(
        seed.admit(&mailbox, ("/terminal", "user"), target).await,
        Admitted::Created
    ));
    if torn {
        file.write_all(b"{").unwrap();
    }
    let notices = std::sync::Mutex::new(Vec::<u64>::new());
    let reply = |id: u64| {
        notices.lock().unwrap().push(id);
        std::future::ready(Ok::<(), String>(()))
    };
    if crash {
        mailbox
            .v2_request(|slot| {
                slot.as_mut().unwrap().fault = Fault::Before;
                Ok(())
            })
            .await
            .unwrap();
        assert!(settle_restart(&shared, cid, nonce, &reply).await.is_err());
        drop(owner);
        drop(mailbox);
        stop_shared(shared).await;
        shared = r3_boot(&root, authority.as_ref().unwrap(), &pool, 2);
        shared
            .turn_view_reconciler
            .record_test_reactions(Arc::new(poise::serenity_prelude::Http::new("")));
        owner = active_owner(&shared, channel).await;
        mailbox = shared.mailbox(cid);
        let persistence = shared.queue_persistence_context(&shared.provider);
        mailbox.v2_ensure_channel(&persistence, cid).await.unwrap();
        owner
            .lock()
            .await
            .recover_no_first_keys(&mailbox)
            .await
            .unwrap();
    }
    for pass in 0..2 {
        let settled = settle_restart(&shared, cid, nonce, &reply);
        if pass == 0
            && let Some((gate, _)) = &marker_gate
        {
            gate.armed.store(true, Ordering::SeqCst);
            let release = async {
                adk_test_support::test_support::wait::await_within(
                    gate.entered.notified(),
                    WAIT_CAP,
                )
                .await;
                let overlap = tokio::time::timeout(WAIT_CAP, gate.other.notified()).await;
                gate.release.notify_one();
                overlap
            };
            let (result, overlap) = tokio::join!(settled, release);
            gate.armed.store(false, Ordering::SeqCst);
            result.unwrap();
            assert!(
                overlap.is_ok(),
                "the other hourglass deletion must enter before releasing the blocked reply"
            );
            use axum::http::Method;
            let calls = gate.calls.lock().unwrap();
            for message in [channel + 3, channel + 4] {
                let ops: Vec<_> = calls
                    .iter()
                    .filter(|(id, _, _)| *id == message)
                    .map(|(_, method, reaction)| (method.clone(), reaction.as_str()))
                    .collect();
                assert_eq!(
                    ops,
                    [
                        (Method::DELETE, "%E2%8F%B3"),
                        (Method::DELETE, "%E2%9E%95"),
                        (Method::DELETE, "%F0%9F%94%84"),
                        (Method::PUT, "%F0%9F%93%AC"),
                    ]
                );
            }
        } else {
            settled.await.unwrap();
        }
    }
    let (expected_queue, expected_notices) = if torn {
        (
            vec![(operation.seed_identity().0, PROMPT)],
            vec![channel + 2, channel + 3, channel + 4],
        )
    } else {
        (
            vec![
                (operation.seed_identity().0, PROMPT),
                (channel + 3, "later"),
                (channel + 4, "last"),
            ],
            vec![channel + 2],
        )
    };
    let mut replied = notices.into_inner().unwrap();
    replied.sort_unstable();
    assert_eq!(replied, expected_notices);
    let mut next = source.clone();
    next.target["execution_nonce"] = json!("successor");
    for (i, (message, expected)) in expected_queue.into_iter().enumerate() {
        let (id, key) = r3_reserve_at(
            &shared,
            channel,
            (message, expected, None),
            &format!("new-{i}"),
            &next,
            false,
            false,
        )
        .await;
        r3_keyed(&shared, channel, &id, &key).await;
        assert_eq!(key.identity.primary, message);
    }
    assert!(
        mailbox
            .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.is_empty()))
            .await
            .unwrap()
    );
    if let Some((_, server)) = marker_gate {
        server.abort();
    }
    set_process_generation_for_tests(None);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn busy_discord_paste_and_direct_input_have_distinct_notices_pg() {
    use crate::services::tui_o::shadow::{CapturedRecord, SourceRange};
    use crate::services::tui_o::writer::input_notices::NoticeOrigin;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    shared
        .turn_view_reconciler
        .record_test_reactions(Arc::new(poise::serenity_prelude::Http::new("")));
    let mut counts = Vec::new();
    for (host, channel) in ["herdr_core", "rex"]
        .into_iter()
        .zip((940_000_000_075_830..).step_by(10))
    {
        let mut target = target(&root, &format!("pane-{host}"), &format!("run-{host}"));
        target["host"] = json!(host);
        super::terminal::bound_session_name(&shared, channel, &target).await;
        let (f, primary, owner) = effect_fixture(
            &shared,
            &root.join(format!("runtime/{host}.json")),
            channel,
            true,
            target,
        )
        .await;
        let (_turn, _actor) = b2b_active(&f, &shared).await;
        let mut source = f.ticket.source.clone().unwrap();
        let mut file = File::create(&source.transcript).unwrap();
        writeln!(file, "{}", user("own", FRAME)).unwrap();
        source.offset = file.metadata().unwrap().len();
        let frame = "[아이메시지 요청 · 시험]\nfollow up";
        let (attempt, key) =
            reserve_receipt(&shared, channel, channel + 2, &source, frame, false).await;
        r3_keyed(&shared, channel, &attempt, &key).await;
        let pasted =
            format!("<pasted_content id=\"abcd\">\n{frame}\n</pasted_content id=\"abcd\">");
        let enqueue = json!({"type":"queue-operation","operation":"enqueue","sessionId":"native","content":pasted});
        writeln!(file, "{enqueue}").unwrap();
        let remove = json!({"type":"queue-operation","operation":"remove","sessionId":"native","content":pasted,
            "reason":"absorbed_mid_turn","commandUuid":"injected"});
        let append = |file: &mut File, row: Value| {
            let start = file.metadata().unwrap().len();
            writeln!(file, "{row}").unwrap();
            CapturedRecord {
                start,
                end: file.metadata().unwrap().len(),
                line: serde_json::to_vec(&row).unwrap(),
            }
        };
        let absorbed = append(&mut file, remove);
        let mut cmd = command(&pasted);
        cmd["attachment"]["source_uuid"] = json!("injected");
        let queued = append(&mut file, cmd);
        writeln!(file, "{}", answer("own-answer", "answered")).unwrap();
        let mut capture = SupplyCapture::new(&f, &root.join(format!("writer-{host}")), true);
        native_poll(&mut capture, &shared).await;
        writeln!(file, "{CLOSE}").unwrap();
        native_poll(&mut capture, &shared).await;
        retired(&owner, &primary, ResultKind::Executed).await;
        retired(&owner, &attempt, ResultKind::Executed).await;
        let port = port(channel, shared.clone(), capture.bindings.clone());
        let direct = append(&mut file, user("typed", &pasted));
        let notices = |row: &CapturedRecord| {
            let origin = NoticeOrigin {
                logical_session: source.target["owner"].as_str().unwrap().into(),
                execution_nonce: source.target["execution_nonce"].as_str().unwrap().into(),
                binding_seq: 1,
                record: SourceRange {
                    source: SourceId {
                        path: source.transcript.clone(),
                        session_id: source.session_id.clone(),
                        dev: source.file[0],
                        ino: source.file[1],
                    },
                    start: row.start,
                    end: row.end,
                },
            };
            usize::from(
                port.project_notice_for_test(channel, row, origin)
                    .unwrap()
                    .is_some(),
            )
        };
        counts.push((
            host,
            notices(&absorbed) + notices(&queued),
            notices(&direct),
        ));
    }
    pool.close().await;
    db.drop().await;
    assert_eq!(counts, [("herdr_core", 0, 1), ("rex", 0, 1)]);
}

pub(in crate::services::discord) mod restarted_stop_tests {
    use super::*;
    use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
    use crate::services::claude_tui::activity;
    use crate::services::discord::admin_host_guard::tests::start_writer_session;
    use crate::services::discord::make_shared_data_for_tests_with_storage as make;
    use crate::services::discord::router::test_fixture::StoredRuntime;
    use crate::services::discord::turn_presence::activity::{
        Activity, Reading, tests::settled_reason,
    };
    use crate::services::discord::turn_stop::codex_stop_delivery::{HostedDelivery, HostedStop};
    use crate::services::discord::turn_stop::codex_stop_delivery_hook_test_support::TestBindingRoot;
    use crate::services::discord::turn_stop::codex_stop_delivery_test_support::{
        Case, capture_stop_events,
    };
    use crate::services::discord::turn_stop::judged_stop::begin_slash_stop;
    use crate::services::discord::turn_stop::stop_host::tests::Fixture as HostFixture;
    use crate::services::provider::cancel_token_claude_interrupt::HOSTED_CANCEL_OVERRIDE;
    use crate::services::session_host::HostKind::{self, HerdrCore, Rex};
    use crate::services::session_host::registry::session_core_rig_tests::{FakeCore, boot_config};
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use crate::services::tui_o::turn_mode::TestConfirmation;
    use crate::services::tui_prompt_dedupe::TEST_LOCK;
    use ProviderKind::{Claude, Codex};

    #[derive(Debug, Clone, Copy)]
    enum Reply {
        First,
        Fresh,
        Several,
        Thread,
        Direct,
        Ended,
        Blocked,
        Retired,
        Submitted,
        ToolRunning,
        ToolDone,
        Compacted,
        Question,
        Permission,
        BackgroundPermission,
        OtherQuestion,
        AfterCompact,
        AfterCompactThread,
        LateHook,
        LateHookThread,
        Background,
        Unclosed,
        NextWork,
        Queued,
        Sending,
        Sent,
    }

    #[test]
    fn slash_stop_reaches_the_codex_input_sent_during_compaction_once_pg() {
        check_stops(
            109730,
            &[
                (Rex, Codex, Reply::AfterCompact),
                (HerdrCore, Codex, Reply::AfterCompactThread),
            ],
        );
    }

    #[test]
    fn slash_stop_reaches_the_restarted_reply_on_the_first_request_pg() {
        use Reply::*;
        check_stops(
            109680,
            &[
                (Rex, Claude, First),
                (Rex, Claude, Several),
                (Rex, Claude, Fresh),
                (HerdrCore, Claude, Several),
                (Rex, Claude, Thread),
                (Rex, Codex, Several),
                (HerdrCore, Codex, Several),
                (HerdrCore, Codex, Thread),
                (Rex, Claude, Ended),
                (HerdrCore, Claude, Blocked),
            ],
        );
    }

    #[test]
    fn slash_stop_leaves_a_direct_claude_turn_after_restart_and_reports_why_pg() {
        check_stops(109690, &[(Rex, Claude, Reply::Direct)]);
    }

    #[test]
    fn slash_stop_on_a_settled_claude_turn_answers_no_active_turn_pg() {
        check_stops(
            109700,
            &[
                (Rex, Claude, Reply::Retired),
                (HerdrCore, Claude, Reply::Retired),
            ],
        );
    }

    #[test]
    fn slash_stop_answers_idle_only_after_the_claude_transcript_closes_pg() {
        check_stops(
            109750,
            &[
                (Rex, Claude, Reply::LateHook),
                (HerdrCore, Claude, Reply::LateHookThread),
                (HerdrCore, Claude, Reply::Background),
                (HerdrCore, Claude, Reply::Unclosed),
                (HerdrCore, Claude, Reply::NextWork),
            ],
        );
    }

    #[test]
    fn slash_stop_does_not_answer_idle_while_a_restarted_input_waits_pg() {
        check_stops(
            109760,
            &[
                (Rex, Claude, Reply::Queued),
                (HerdrCore, Claude, Reply::Sending),
                (HerdrCore, Claude, Reply::Sent),
            ],
        );
    }

    #[test]
    fn slash_stop_reaches_a_restarted_claude_turn_without_open_text_pg() {
        use Reply::*;
        check_stops(
            109710,
            &[
                (Rex, Claude, Submitted),
                (Rex, Claude, ToolRunning),
                (HerdrCore, Claude, ToolRunning),
                (Rex, Claude, ToolDone),
                (Rex, Claude, Compacted),
            ],
        );
    }

    #[test]
    fn slash_stop_reaches_a_restarted_claude_turn_waiting_for_an_answer_pg() {
        use Reply::*;
        check_stops(
            109720,
            &[
                (HerdrCore, Claude, Question),
                (HerdrCore, Claude, Permission),
                (HerdrCore, Claude, BackgroundPermission),
                (HerdrCore, Claude, OtherQuestion),
            ],
        );
    }

    #[test]
    fn slash_stop_cancels_a_restarted_codex_prompt_once_pg() {
        check_stops(
            109740,
            &[
                (HerdrCore, Codex, Reply::Permission),
                (Rex, Codex, Reply::Question),
            ],
        );
    }

    fn check_stops(first: u64, cases: &[(HostKind, ProviderKind, Reply)]) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .on_thread_start(|| HOSTED_CANCEL_OVERRIDE.set(Some(true)))
            .build()
            .unwrap();
        let _host = HostFixture::new();
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _switch = Switch::on();
        let db = runtime.block_on(TestPostgresDb::create());
        let pool = runtime.block_on(db.connect_and_migrate());
        let session_root = crate::config::runtime_root().unwrap();
        let _log = TestBindingRoot::enter(Some(&session_root));
        let mut failures = Vec::new();
        for (index, &(kind, ref provider, reply)) in cases.iter().enumerate() {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path();
            let n = first + index as u64;
            let case = runtime.block_on(Case::new(make, &pool, &session_root, provider.clone(), n));
            let channel = case.channel.get();
            let _turns = TestConfirmation::new(channel);
            let core = FakeCore::start(kind);
            let mut record = case.record.clone();
            let hosts = runtime.block_on(core.take_over_stored(&pool, &mut record, &[]));
            let _scope = if matches!(
                reply,
                Reply::Thread | Reply::AfterCompactThread | Reply::LateHookThread
            ) {
                drop(hosts);
                let parent = channel + 100;
                let config = boot_config(
                    (&record.owner.owner_node, &parent.to_string(), provider),
                    kind,
                    &[&core],
                );
                let relation = force_relation_for_test(channel, Relation::Child { parent });
                (
                    crate::config::session_hosts::force_config_for_test(&config),
                    Some(relation),
                )
            } else {
                (hosts, None)
            };
            let asked = match reply {
                Reply::Question | Reply::OtherQuestion => Some(("AskUserQuestion", json!({}))),
                Reply::Permission => Some(("Bash", json!({}))),
                Reply::BackgroundPermission => Some(("Bash", json!({"run_in_background":true}))),
                _ => None,
            };
            let status = if asked.is_some() || matches!(reply, Reply::Blocked) {
                "blocked"
            } else if matches!(
                reply,
                Reply::LateHook | Reply::LateHookThread | Reply::Unclosed | Reply::NextWork
            ) {
                "idle"
            } else {
                "working"
            };
            core.world().sessions[0].report(status);
            let stored = StoredRuntime::at(dir);
            let mut before = runtime.block_on(stored.restart(case.shared.clone()));
            Arc::get_mut(&mut before)
                .unwrap()
                .restart
                .current_generation = 1;
            let count = match reply {
                Reply::Submitted => 0,
                Reply::First => 1,
                _ => 4,
            };
            runtime.block_on(record_reply(&before, &case, dir, &record, count));
            let compact = matches!(reply, Reply::AfterCompact | Reply::AfterCompactThread);
            if compact {
                runtime.block_on(input_during_compact(&before, &case, dir, &record));
            }
            if matches!(reply, Reply::Queued | Reply::Sending | Reply::Sent) {
                runtime.block_on(next_input(&before, &case, &record, reply));
            }
            let shared = runtime.block_on(stored.restart(before));
            activity::forget_for_tests(&case.owner.logical_key);
            let waits = matches!(
                reply,
                Reply::NextWork | Reply::Queued | Reply::Sending | Reply::Sent
            );
            if waits || matches!(reply, Reply::Direct | Reply::Ended | Reply::Retired) {
                case.append_claude_row(json!({"type":"system","subtype":"turn_duration"}));
            }
            let closed = matches!(
                reply,
                Reply::LateHook | Reply::LateHookThread | Reply::Background
            );
            if matches!(reply, Reply::LateHook) {
                case.append_claude_row(json!({"type":"queue-operation","operation":"enqueue",
                "sessionId":"parent","content":"next-local"}));
            }
            if closed {
                case.append_claude_row(json!({"type":"system","subtype":"stop_hook_summary",
                "sessionId":"parent","timestamp":chrono::Utc::now(),"toolUseID":"stop",
                "preventedContinuation":false,"hookErrors":[]}));
            }
            if matches!(reply, Reply::NextWork) {
                let (logical, nonce) = (&case.owner.logical_key, &record.execution_nonce);
                crate::services::tui_prompt_dedupe::admit_hosted_execution(logical, nonce);
                let settled = runtime.block_on(settled_reason(&shared, provider, channel));
                assert_eq!(settled, "closed");
                let read = runtime.block_on(Reading::supervised_for_tests(&shared, case.channel));
                assert_eq!(read.observed.activity, Activity::Idle);
                core.world().sessions[0].report("working");
            }
            if matches!(reply, Reply::Retired) {
                runtime
                    .block_on(
                        sqlx::query(
                            "UPDATE sessions SET active_turn_nonce=NULL WHERE channel_id=$1",
                        )
                        .bind(channel.to_string())
                        .execute(&pool),
                    )
                    .unwrap();
            }
            if matches!(reply, Reply::ToolRunning | Reply::ToolDone) {
                case.append_claude_row(json!({"type":"assistant","sessionId":"parent",
                "timestamp":chrono::Utc::now(),"message":{"role":"assistant","content":[
                {"type":"tool_use","id":"fg","name":"Bash","input":{}}]}}));
            }
            if matches!(reply, Reply::ToolDone) {
                case.append_claude_row(json!({"type":"user","sessionId":"parent",
                "timestamp":chrono::Utc::now(),"message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"fg","content":"ok"}]}}));
            }
            if matches!(reply, Reply::Compacted) {
                case.append_claude_row(json!({"type":"system","subtype":"compact_boundary",
                "compactMetadata":{"trigger":"auto"},"sessionId":"parent",
                "timestamp":chrono::Utc::now()}));
                case.append_claude_row(json!({"type":"user","uuid":"summary","isCompactSummary":true,
                "isVisibleInTranscriptOnly":true,"sessionId":"parent","timestamp":chrono::Utc::now(),
                "message":{"role":"user","content":"This session is being continued"}}));
                case.append_claude_row(part(9));
            }
            if matches!(reply, Reply::Direct | Reply::OtherQuestion) {
                case.append_claude_row(json!({"type":"user","uuid":"other","sessionId":"parent",
                "timestamp":chrono::Utc::now(),"message":{"role":"user","content":"private direct input"}}));
                case.append_claude_row(part(9));
            } else if *provider == Claude && !matches!(reply, Reply::Fresh) {
                activity::advance_clock_for_tests(
                    &case.owner.logical_key,
                    chrono::Duration::seconds(8),
                );
            }
            if let Some((name, input)) = &asked
                && *provider == Claude
            {
                case.append_claude_row(json!({"type":"assistant","sessionId":"parent",
                "timestamp":chrono::Utc::now(),"message":{"role":"assistant","stop_reason":"tool_use",
                "content":[{"type":"tool_use","id":"asked","name":name,"input":input}]}}));
            }
            if matches!(reply, Reply::LateHook) {
                let (queued, _) =
                    runtime.block_on(begin_slash_stop(&shared, provider, case.channel));
                assert!(matches!(queued, CommandStop::HostRefused));
                assert!(core.world().sessions[0].keys.is_empty());
                case.append_claude_row(json!({"type":"queue-operation","operation":"remove",
                "sessionId":"parent","content":"next-local"}));
            }
            let (logs, _capture) = capture_stop_events();
            let (stop, _) = runtime.block_on(begin_slash_stop(&shared, provider, case.channel));
            let sent = matches!(
                stop,
                CommandStop::Hosted(HostedStop::Requested(HostedDelivery::Sent))
            );
            let codex_prompt = asked.is_some() && *provider == Codex;
            if (compact || codex_prompt) && sent {
                assert_eq!(core.world().sessions[0].keys.len(), 1);
                let again = runtime.block_on(begin_slash_stop(&shared, provider, case.channel));
                assert!(matches!(
                    again.0,
                    CommandStop::Hosted(HostedStop::AlreadyRequested)
                ));
                assert_eq!(core.world().sessions[0].keys.len(), 1);
            }
            if compact && sent {
                case.append_claude_row(codex_event("task_complete", "turn-b"));
                case.append_claude_row(json!({"timestamp":chrono::Utc::now(),"type":"event_msg",
                    "payload":{"type":"task_started","turn_id":"direct"}}));
                for row in codex_input("direct", "from the terminal") {
                    case.append_claude_row(row);
                }
                let direct = runtime.block_on(begin_slash_stop(&shared, provider, case.channel));
                assert!(matches!(direct.0, CommandStop::HostRefused));
            }
            let events = logs.lock().unwrap();
            let keys = core.world().sessions[0].keys.clone();
            let ok = match reply {
                _ if waits
                    || matches!(
                        reply,
                        Reply::Direct | Reply::OtherQuestion | Reply::Blocked | Reply::Unclosed
                    ) =>
                {
                    let reason = match reply {
                        Reply::Blocked | Reply::Unclosed | Reply::NextWork => "foreground",
                        Reply::Direct | Reply::OtherQuestion => "foreign_prompt",
                        _ => "queued_input",
                    };
                    matches!(stop, CommandStop::HostRefused)
                        && keys.is_empty()
                        && events
                            .iter()
                            .filter(|s| s.contains("restarted stop refused") && s.contains(reason))
                            .count()
                            == 1
                        && events.iter().all(|s| !s.contains("private direct input"))
                }
                _ if closed || matches!(reply, Reply::Ended | Reply::Retired) => {
                    matches!(stop, CommandStop::NoActiveTurn) && keys.is_empty()
                }
                _ => sent && matches!(keys.as_slice(), [key] if key == "esc" || key == "escape"),
            };
            if !ok {
                failures.push(format!(
                    "{kind:?} {provider:?} {reply:?} sent={sent} keys={keys:?} {events:?}"
                ));
            }
            assert_eq!(case.escapes(), 0);
        }
        assert!(failures.is_empty(), "{failures:#?}");
        runtime.block_on(pool.close());
        runtime.block_on(db.drop());
    }

    fn part(i: usize) -> Value {
        json!({"type":"assistant","uuid":format!("part-{i}"),"sessionId":"parent",
        "timestamp":chrono::Utc::now(),"apiBlockIndex":i,"message":{"id":"reply","role":"assistant",
        "stop_reason":null,"content":[{"type":"text","text":format!("part {i}")}]}})
    }

    fn reply_source(
        case: &Case,
        record: &HostedExecution,
    ) -> crate::domain::human_input::native_source::Source {
        let location = record.location.as_ref().unwrap();
        let target = json!({"host":location.host, "owner":record.owner.logical_key,
            "root":location.socket_addr, "execution_nonce":record.execution_nonce});

        let (dev, ino) =
            crate::services::tui_o::shadow::capture::file_identity(&case.path.metadata().unwrap());
        crate::domain::human_input::native_source::Source {
            target,
            provider: case.provider.as_str().into(),
            session_id: "parent".into(),
            transcript: case.path.clone(),
            file: [dev, ino],
            offset: 0,
            binding_watermark: None,
        }
    }

    async fn next_input(
        shared: &Arc<SharedData>,
        case: &Case,
        record: &HostedExecution,
        reply: Reply,
    ) {
        let channel = case.channel.get();
        if matches!(reply, Reply::Queued) {
            use crate::services::turn_orchestrator::test_support::queue_item;
            let item = queue_item(channel, channel + 2, 7, 1, "next");
            shared
                .mailbox(case.channel)
                .v2_request(move |slot| {
                    assert!(slot.as_mut().unwrap().enqueue(&item)?);
                    Ok(())
                })
                .await
                .unwrap();
            return;
        }
        let mut source = reply_source(case, record);
        source.offset = case.path.metadata().unwrap().len();
        let (id, key) = reserve_receipt(shared, channel, channel + 2, &source, "next", false).await;
        if matches!(reply, Reply::Sent) {
            r3_keyed(shared, channel, &id, &key).await;
        }
    }

    async fn input_during_compact(
        shared: &Arc<SharedData>,
        case: &Case,
        dir: &Path,
        record: &HostedExecution,
    ) {
        let channel = case.channel.get();
        case.append_claude_row(json!({"type":"event_msg","payload":{"type":"item_started",
            "turn_id":"turn-a","item":{"type":"ContextCompaction"}}}));
        let mut source = reply_source(case, record);
        source.offset = case.path.metadata().unwrap().len();
        let frame = crate::services::claude_tui::busy_inject::frame(
            "discord", "7", "tester", "ab12cd34", FRAME,
        );
        let (id, key) = reserve_receipt(shared, channel, channel + 2, &source, &frame, false).await;
        r3_keyed(shared, channel, &id, &key).await;
        case.append_claude_row(json!({"type":"compacted","payload":{"turn_id":"turn-a"}}));
        for row in codex_reply("turn-a", "done", "final_answer") {
            case.append_claude_row(row);
        }
        let owner = active_owner(shared, channel).await;
        let f = receipt_fixture(&owner, &id, &dir.join("next-frames.json")).await;
        let mut capture = SupplyCapture::new(&f, &dir.join("next-writer"), true);
        case.next_codex_turn()();
        for row in codex_input("turn-b", &frame).into_iter().chain(codex_reply(
            "turn-b",
            "working",
            "commentary",
        )) {
            case.append_claude_row(row);
        }
        native_poll(&mut capture, shared).await;
        native_poll(&mut capture, shared).await;
        assert!(!owned_receipts(&owner, &id).await.is_empty());
    }

    pub(in crate::services::discord) async fn record_reply(
        shared: &Arc<SharedData>,
        case: &Case,
        dir: &Path,
        record: &HostedExecution,
        count: usize,
    ) {
        let channel = case.channel.get();
        let source = reply_source(case, record);
        let (id, key) = reserve_receipt(shared, channel, channel + 1, &source, "go", true).await;
        r3_keyed(shared, channel, &id, &key).await;
        let owner = active_owner(shared, channel).await;
        let f = receipt_fixture(&owner, &id, &dir.join("frames.json")).await;
        let mut run = b2b_context(channel, channel + 1);
        run.turn_nonce = Some(f.ticket.owning_episode.as_ref().unwrap().turn_nonce.clone());
        run.session_key =
            sqlx::query_scalar("SELECT session_key FROM sessions WHERE channel_id=$1")
                .bind(channel.to_string())
                .fetch_one(shared.pg_pool.as_ref().unwrap())
                .await
                .unwrap();
        start_writer_session(shared, &run).await;
        if case.provider == Codex {
            for row in codex_input("turn-a", "go") {
                case.append_claude_row(row);
            }
        }
        for i in 0..count {
            if case.provider == Claude {
                case.append_claude_row(part(i));
            } else {
                for row in codex_reply("turn-a", &format!("part {i}"), "commentary") {
                    case.append_claude_row(row);
                }
            }
        }
        let mut capture = SupplyCapture::new(&f, &dir.join("writer"), true);
        native_poll(&mut capture, shared).await;
        assert!(
            !owned_receipts(&owner, &id).await.is_empty(),
            "{:?} user receipt",
            case.provider
        );
    }
}
